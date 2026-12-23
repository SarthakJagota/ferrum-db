"""Verify snapshots and AOF compaction on isolated servers."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import statistics
from tempfile import TemporaryDirectory
import threading
import time

from active_expiration import ENGINES, connect
from persistence import LIMIT, TARGET, expect, server

SIZES = (1000, 5000)
TRIALS = 3


def populate(client, count):
    keys = [f"key:{i:05d}".encode("ascii") for i in range(count)]
    values = dict.fromkeys(keys, b"a" * 128)
    for offset in range(0, count, 100):
        batch = [field for key in keys[offset:offset + 100] for field in (key, values[key])]
        if client.call(b"MSET", *batch) != "+OK":
            raise AssertionError("initial MSET failed")
    for value in (b"b" * 128, b"c" * 128, b"d" * 128):
        for key in keys[::5]:
            if client.call(b"SET", key, value) != "+OK":
                raise AssertionError("repeat SET failed")
            values[key] = value
    removed = keys[-count // 10:]
    for offset in range(0, len(removed), 100):
        batch = removed[offset:offset + 100]
        if client.call(b"DEL", *batch) != len(batch):
            raise AssertionError("delete count mismatch")
    for key in removed:
        values[key] = None
    for key, value in ((b"\0\xff", b"\0\r\n\xff"), (b"empty", b"")):
        if client.call(b"SET", key, value) != "+OK":
            raise AssertionError("binary SET failed")
        values[key] = value
    return values


def verify_state(client, values, deadline, expired=False):
    keys = list(values)
    for offset in range(0, len(keys), 100):
        group = keys[offset:offset + 100]
        actual = client.call(b"MGET", *group)
        if actual != [values[key] for key in group]:
            raise AssertionError(f"state mismatch in batch beginning at offset {offset}")
    live = sum(value is not None for value in values.values())
    if client.call(b"DBSIZE") != live:
        raise AssertionError("unexpected physical count")
    remaining = client.call(b"PTTL", b"volatile")
    expected = deadline - time.time_ns() // 1_000_000
    if not 0 < remaining <= 60_000 or abs(remaining - expected) > 500:
        raise AssertionError(f"absolute deadline mismatch {remaining} vs {expected}")
    if expired and client.call(b"PTTL", b"offline") != -2:
        raise AssertionError("offline expiration was restored as a live key")
    return live, remaining


def timed_operation(client, endpoint, command):
    ready = threading.Event()
    stop = threading.Event()

    def ping():
        samples = []
        with connect(endpoint) as peer:
            while not stop.is_set():
                began = time.perf_counter_ns()
                if peer.call(b"PING") != "+PONG":
                    raise AssertionError("foreground PING failed")
                samples.append((began, time.perf_counter_ns()))
                ready.set()
        return samples

    with ThreadPoolExecutor(max_workers=1) as pool:
        worker = pool.submit(ping)
        try:
            if not ready.wait(timeout=LIMIT):
                raise RuntimeError("foreground probe did not start")
            start = time.perf_counter_ns()
            if client.call(command) != "+OK":
                raise AssertionError(f"{command!r} failed")
            end = time.perf_counter_ns()
        finally:
            stop.set()
        samples = worker.result(timeout=LIMIT)
    overlapping = [(last - first) / 1000 for first, last in samples if first < end and last > start]
    return (end - start) / 1000, max(overlapping, default=None)


def run_trial(engine, directory, count, demonstrate):
    snapshot = directory / "checkpoint.snap"
    with server(engine, directory, "no", options=("--snapshot-file", snapshot),
                expiry_interval=0) as endpoint, connect(endpoint) as client:
        values = populate(client, count)
        deadline = time.time_ns() // 1_000_000 + 60_000
        if client.call(b"SET", b"volatile", b"deadline", b"PXAT", str(deadline).encode()) != "+OK":
            raise AssertionError("volatile SET failed")
        values[b"volatile"] = b"deadline"
        if demonstrate:
            offline_deadline = time.time_ns() // 1_000_000 + 450
            expect(client, "SET offline PXAT", "+OK", b"SET", b"offline", b"short",
                   b"PXAT", str(offline_deadline).encode())
        save_us, save_ping = timed_operation(client, endpoint, b"SAVE")
        snapshot_size = int(client.info(b"PERSISTENCE")["ferrumdb_snapshot_last_size_bytes"])
        if snapshot_size != snapshot.stat().st_size:
            raise AssertionError("snapshot size mismatch")
    if demonstrate:
        time.sleep(max(0, (offline_deadline - time.time_ns() // 1_000_000) / 1000) + .03)
        values[b"offline"] = None

    with server(engine, directory, "no", expiry_interval=0) as endpoint, connect(endpoint) as client:
        live, ttl = verify_state(client, values, deadline, demonstrate)
        initial = client.info(b"PERSISTENCE")
        before = int(initial["aof_current_size"])
        before_records = int(initial["ferrumdb_aof_current_file_records"])
        before_replay = int(initial["ferrumdb_aof_replay_duration_us"])
        compact_us, compact_ping = timed_operation(client, endpoint, b"FERRUMDB.COMPACT")
        compacted = client.info(b"PERSISTENCE")
        after = int(compacted["aof_current_size"])
        after_records = int(compacted["ferrumdb_aof_current_file_records"])
        if after != (directory / "restart.aof").stat().st_size or not after < before:
            raise AssertionError("unexpected compacted AOF size")

    with server(engine, directory, "no") as endpoint, connect(endpoint) as client:
        live_again, ttl_again = verify_state(client, values, deadline, demonstrate)
        current = client.info(b"PERSISTENCE")
        after_replay = int(current["ferrumdb_aof_replay_duration_us"])
        if int(current["ferrumdb_aof_replayed_records"]) != after_records:
            raise AssertionError("replay did not see the compacted frame count")
        if demonstrate:
            print(f"{engine} recovered {live_again}/{live} live keys and verified all {len(values)} expected values or misses")
            print(f"PTTL volatile after compaction and restart -> {ttl_again} ms (before compaction {ttl} ms)")
            expect(client, "PTTL expired offline", -2, b"PTTL", b"offline")
            expect(client, "SET after compacted restart", "+OK", b"SET", b"after", b"appended")
    if demonstrate:
        with server(engine, directory, "no") as endpoint, connect(endpoint) as client:
            expect(client, "GET after second restart", b"appended", b"GET", b"after")

    with server(engine, directory, "disabled", options=("--restore-snapshot", snapshot)) as endpoint:
        with connect(endpoint) as client:
            restored, snapshot_ttl = verify_state(client, values, deadline, demonstrate)
            restore_us = int(client.info(b"PERSISTENCE")["ferrumdb_snapshot_restore_duration_us"])
            if demonstrate:
                print(f"Explicit snapshot restore -> {restored} live keys, volatile PTTL {snapshot_ttl} ms")
    return (before, after, 100 * (before - after) / before, before_records, after_records,
            compact_us, snapshot_size, save_us, before_replay, after_replay, restore_us,
            save_ping, compact_ping)


def format_row(values):
    return " ".join("n/a" if v is None else str(v) if isinstance(v, int) else f"{v:.2f}" for v in values)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--measure", action="store_true", help="run three trials per dataset size and engine")
    options = parser.parse_args()
    TARGET.mkdir(parents=True, exist_ok=True)
    print("engine base_keys trial before_B after_B reduction_pct frames_before frames_after "
          "compact_rtt_us snapshot_B save_rtt_us before_replay_us after_replay_us "
          "restore_us save_overlapping_ping_max_us compact_overlapping_ping_max_us", flush=True)
    if not options.measure:
        for engine in ENGINES:
            with TemporaryDirectory(prefix="ferrum-compact-", dir=TARGET) as directory:
                result = run_trial(engine, Path(directory), 1000, True)
            print(engine, 1000, "demo", format_row(result), flush=True)
        return

    samples = {(engine, size): [] for engine in ENGINES for size in SIZES}
    for trial in range(TRIALS):
        for engine in (ENGINES if trial % 2 == 0 else ENGINES[::-1]):
            for count in (SIZES if trial % 2 == 0 else SIZES[::-1]):
                with TemporaryDirectory(prefix="ferrum-compact-bench-", dir=TARGET) as directory:
                    result = run_trial(engine, Path(directory), count, False)
                samples[engine, count].append(result)
                print(engine, count, trial + 1, format_row(result), flush=True)
    for (engine, count), rows in samples.items():
        columns = ([value for value in column if value is not None] for column in zip(*rows))
        print(engine, count, "median",
              format_row(statistics.median(column) if column else None for column in columns), flush=True)


if __name__ == "__main__":
    main()
