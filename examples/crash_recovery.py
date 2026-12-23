"""Demonstrate process-crash recovery or compare four durability configurations."""

import argparse
import os
from pathlib import Path
import statistics
import subprocess
from tempfile import TemporaryDirectory
import time

from active_expiration import ENGINES, connect
from database_client import read_reply
from persistence import LIMIT, TARGET, describe, expect, server, server_args
from resp2_client import request

POLICIES = ("disabled", "always", "everysec", "no")
TRIALS = 3
WINDOW_SECONDS = 2.4
VALUE = b"x" * 128


def demonstrate(engine, directory):
    journal = directory / "restart.aof"
    with server(engine, directory, "always", crash=True, expiry_interval=0) as endpoint:
        with connect(endpoint) as client:
            print(engine, "initial server")
            expect(client, "SET name FerrumDB", "+OK", b"SET", b"name", b"FerrumDB")
            expect(client, "SET binary", "+OK", b"SET", b"\0\xff", b"\0\r\n\xff")
            expect(client, "SET volatile PX 60000", "+OK",
                   b"SET", b"volatile", b"value", b"PX", b"60000")
            before = client.call(b"PTTL", b"volatile")
            print(f"PTTL before crash -> {before}")
            expect(client, "SET expires while offline", "+OK",
                   b"SET", b"offline", b"gone", b"PX", b"150")
            expect(client, "INCR count", 1, b"INCR", b"count")
            expect(client, "MSET left one right two", "+OK",
                   b"MSET", b"left", b"one", b"right", b"two")
            describe(client)
    print("Terminated isolated server without shutdown")
    time.sleep(.2)

    with server(engine, directory, "always", crash=True) as endpoint, connect(endpoint) as client:
        print(engine, "strict restart")
        expect(client, "GET name", b"FerrumDB", b"GET", b"name")
        expect(client, "GET binary", b"\0\r\n\xff", b"GET", b"\0\xff")
        expect(client, "GET count", b"1", b"GET", b"count")
        expect(client, "MGET left right", [b"one", b"two"], b"MGET", b"left", b"right")
        expect(client, "PTTL expired during restart", -2, b"PTTL", b"offline")
        after = client.call(b"PTTL", b"volatile")
        print(f"PTTL after restart -> {after}")
        if not 0 < after <= before <= 60_000:
            raise AssertionError("absolute deadline was not preserved")
        recovered = describe(client)
        if recovered["ferrumdb_aof_recovery_expirations"] != "1":
            raise AssertionError("startup did not journal the expiration")
        prefix_size = int(recovered["aof_current_size"])
        expect(client, "MSET final batch", "+OK", b"MSET", b"tail-a", b"a", b"tail-b", b"b")

    with journal.open("r+b") as damaged:
        damaged.truncate(journal.stat().st_size - 2)
    original = journal.read_bytes()
    rejection = subprocess.run(server_args(engine, directory, "always", "strict"),
                               cwd=directory, stdin=subprocess.DEVNULL, capture_output=True,
                               text=True, timeout=LIMIT,
                               creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    if not rejection.returncode or "truncated" not in rejection.stderr:
        raise AssertionError(f"expected strict rejection, received {rejection.stderr!r}")
    print(f"Strict recovery -> exit {rejection.returncode}, {rejection.stderr.strip()}")

    with server(engine, directory, "everysec", recovery="truncate-tail") as endpoint:
        with connect(endpoint) as client:
            print(engine, "explicit tail repair")
            expect(client, "MGET left right", [b"one", b"two"], b"MGET", b"left", b"right")
            expect(client, "MGET tail-a tail-b", [None, None], b"MGET", b"tail-a", b"tail-b")
            repaired = describe(client)
            backup = directory / "restart.aof.tail-backup"
            if backup.read_bytes() != original:
                raise AssertionError("backup differs from the damaged journal")
            if (int(repaired["ferrumdb_aof_repaired_bytes"]) != len(original) - prefix_size
                    or int(repaired["aof_current_size"]) != prefix_size):
                raise AssertionError("wrong repaired length")
            print(f"Backup preserved all {len(original)} original bytes")
            expect(client, "SET after repair", "+OK", b"SET", b"appended", b"ok")


def measure(directory, policy):
    with server("mutex", directory, policy) as endpoint, connect(endpoint) as client:
        wire = request(b"SET", b"bench", VALUE)
        for _ in range(10):
            if client.call(b"SET", b"bench", VALUE) != "+OK":
                raise RuntimeError("SET warmup failed")
        initial = client.info(b"PERSISTENCE")
        latencies = []
        start = time.perf_counter_ns()
        deadline = start + int(WINDOW_SECONDS * 1e9)
        while (began := time.perf_counter_ns()) < deadline:
            client.connection.sendall(wire)
            if read_reply(client.reader) != "+OK":
                raise RuntimeError("SET trial failed")
            latencies.append(time.perf_counter_ns() - began)
        elapsed = time.perf_counter_ns() - start
        final = client.info(b"PERSISTENCE")
        if final["ferrumdb_aof_fsync_policy"] != policy:
            raise AssertionError("server selected a different durability policy")
        count = len(latencies)
        sync_count = int(final["ferrumdb_aof_sync_count"]) - int(initial["ferrumdb_aof_sync_count"])
        if (policy == "always" and sync_count != count
                or policy == "everysec" and sync_count < 2
                or policy in ("disabled", "no") and sync_count != 0):
            raise AssertionError(f"unexpected sync count for {policy}: {sync_count}")
        latencies.sort()
        return (elapsed / 1e9, count, count * 1e9 / elapsed, statistics.mean(latencies) / 1000,
                *(latencies[(p * count - 1) // 100] / 1000 for p in (50, 95, 99)),
                int(final["aof_current_size"]), sync_count,
                int(final["ferrumdb_aof_sync_micros_total"]) - int(initial["ferrumdb_aof_sync_micros_total"]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--measure", action="store_true", help="compare four policies on the mutex engine")
    options = parser.parse_args()
    TARGET.mkdir(parents=True, exist_ok=True)
    if not options.measure:
        for engine in ENGINES:
            with TemporaryDirectory(prefix="ferrum-crash-", dir=TARGET) as directory:
                demonstrate(engine, Path(directory))
        return

    samples = {policy: [] for policy in POLICIES}
    print("mutex engine, one client, 128-byte values, 10 SET warmup operations")
    print("policy trial seconds SETs SET/s mean_us p50_us p95_us p99_us journal_bytes syncs sync_total_us",
          flush=True)
    for trial in range(TRIALS):
        for policy in POLICIES[trial:] + POLICIES[:trial]:
            with TemporaryDirectory(prefix="ferrum-crash-bench-", dir=TARGET) as directory:
                row = measure(Path(directory), policy)
            samples[policy].append(row)
            print(policy, trial + 1, f"{row[0]:.4f}", row[1],
                  *(f"{v:.2f}" for v in row[2:7]), *row[7:], flush=True)
    for policy, rows in samples.items():
        row = tuple(statistics.median(column) for column in zip(*rows))
        print(policy, "median", f"{row[0]:.4f}", row[1],
              *(f"{v:.2f}" for v in row[2:7]), *row[7:], flush=True)


if __name__ == "__main__":
    main()
