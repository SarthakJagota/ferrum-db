"""Observe active expiration on private loopback servers. Standard library only."""

import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import queue
import socket
import statistics
import subprocess
import threading
import time

from database_client import read_reply
from resp2_client import request

KEYS = 1000
CONTROLS = 4
PAYLOAD = b"x" * 128
ENGINES = ("mutex", "dedicated")


@contextmanager
def server(engine, interval, batch):
    root = Path(__file__).resolve().parents[1]
    target = Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
    exe = target / "release" / ("ferrumdb.exe" if os.name == "nt" else "ferrumdb")
    args = [exe, "--port", "0", "--engine", engine, "--interactive",
            "--expiry-interval-ms", str(interval), "--expiry-batch-size", str(batch)]
    if engine == "dedicated":
        args += ["--queue-capacity", "1"]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                          creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) as child:
        startup = queue.Queue()

        def read_startup():
            for _ in range(2):
                startup.put(child.stdout.readline().strip())

        reader = threading.Thread(target=read_startup, daemon=True)
        reader.start()
        try:
            banner, address = startup.get(timeout=10), startup.get(timeout=10)
            prefix = "Listening on 127.0.0.1:"
            if not banner.startswith("FerrumDB v") or not address.startswith(prefix):
                raise RuntimeError(f"unexpected server output {banner!r}, {address!r}")
            yield ("127.0.0.1", int(address.removeprefix(prefix)))
            child.stdin.write("shutdown\n")
            child.stdin.flush()
            code = child.wait(timeout=5)
            result = child.stdout.readline().strip()
            if code != 0 or not result.startswith("Shutdown graceful ") or "panics=0" not in result:
                raise RuntimeError(f"server shutdown failed ({code}): {result}")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=5)
            reader.join(timeout=5)


class Client:
    def __init__(self, connection, reader):
        self.connection = connection
        self.reader = reader

    def call(self, *parts):
        self.connection.sendall(request(*parts))
        return read_reply(self.reader)

    def write_all(self, commands):
        self.connection.sendall(b"".join(request(*parts) for parts in commands))
        for _ in commands:
            if read_reply(self.reader) != "+OK":
                raise RuntimeError("fixture SET failed")

    def info(self, section):
        reply = self.call(b"INFO", section)
        return dict(line.split(":", 1) for line in reply.decode("ascii").splitlines() if ":" in line)


@contextmanager
def connect(address):
    with socket.create_connection(address, timeout=5) as sock:
        sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        with sock.makefile("rb") as reader:
            yield Client(sock, reader)


def trial(engine, interval, batch, measure):
    with server(engine, interval, batch) as addr, connect(addr) as control:
        keep = [f"keep:{i:04}".encode() for i in range(CONTROLS)]
        control.write_all([(b"SET", key, PAYLOAD) for key in keep])
        wall_ms = time.time_ns() // 1_000_000
        monotonic = time.monotonic()
        ttl_ms = 1400
        deadline = monotonic + ttl_ms / 1000
        absolute = str(wall_ms + ttl_ms).encode()
        control.write_all([(b"SET", f"exp:{i:04}".encode(), PAYLOAD, b"PXAT", absolute) for i in range(KEYS)])
        initial = control.call(b"DBSIZE")
        before = control.info(b"MEMORY")
        before_stats = control.info(b"STATS")
        assert initial == KEYS + CONTROLS
        assert int(before_stats["ferrumdb_expiration_index_entries"]) == KEYS

        stop = threading.Event()
        samples = []
        failures = []

        def foreground():
            try:
                with connect(addr) as client:
                    while not stop.is_set():
                        start = time.monotonic()
                        if client.call(b"PING") != "+PONG":
                            raise RuntimeError("unexpected PING result")
                        end = time.monotonic()
                        if start >= deadline:
                            samples.append((end - start) * 1e6)
            except Exception as error:
                failures.append(error)

        reader = threading.Thread(target=foreground) if measure else None
        if reader:
            reader.start()
        try:
            last_zero_cycle = int(before_stats["ferrumdb_expiration_cycles"])
            while True:
                stats = control.info(b"STATS")
                active = int(stats["ferrumdb_active_expirations"])
                observed = time.monotonic()
                if active == KEYS:
                    break
                if active == 0:
                    last_zero_cycle = int(stats["ferrumdb_expiration_cycles"])
                if observed > deadline + 12:
                    raise TimeoutError("physical cleanup did not finish")
                time.sleep(interval / 4000)
        finally:
            stop.set()
            if reader:
                reader.join(timeout=6)
                if reader.is_alive():
                    raise TimeoutError("foreground connection did not stop")
        if failures:
            raise failures[0]

        physical = control.call(b"DBSIZE")
        after = control.info(b"MEMORY")
        assert physical == CONTROLS
        assert int(stats["ferrumdb_lazy_expirations"]) == 0
        assert int(stats["expired_keys"]) == KEYS
        assert int(stats["ferrumdb_expiration_index_entries"]) == 0
        assert int(stats["ferrumdb_expiration_index_key_capacity_bytes"]) == 0
        assert all(control.call(b"GET", key) == PAYLOAD for key in keep)
        logical = "ferrumdb_dataset_bytes"
        retained = "ferrumdb_buffer_capacity_bytes"
        assert int(before[logical]) - int(after[logical]) == KEYS * (len(b"exp:0000") + len(PAYLOAD))
        assert int(before[retained]) > int(after[retained])
        index_bytes = int(before_stats["ferrumdb_expiration_index_key_capacity_bytes"])

        if not measure:
            print(f"{engine}: DBSIZE {initial} -> {physical}. All {CONTROLS} persistent controls readable.")
            print(f"  expired={stats['expired_keys']} active={active} lazy={stats['ferrumdb_lazy_expirations']}"
                  f" index={before_stats['ferrumdb_expiration_index_entries']} -> {stats['ferrumdb_expiration_index_entries']}")
            print(f"  dataset {before[logical]} -> {after[logical]} bytes,"
                  f" retained primary buffers {before[retained]} -> {after[retained]} bytes,"
                  f" retained index key buffers {index_bytes} -> 0 bytes")
            return None

        samples.sort()
        seconds = observed - deadline
        cycles = int(stats["ferrumdb_expiration_cycles"]) - last_zero_cycle
        p95 = samples[(95 * len(samples) - 1) // 100] if samples else float("nan")
        return (seconds * 1000, KEYS / seconds, KEYS / cycles, p95, len(samples), index_bytes)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--measure", action="store_true", help="repeat a small loopback measurement")
    args = parser.parse_args()
    if not args.measure:
        for engine in ENGINES:
            trial(engine, interval=100, batch=128, measure=False)
        return
    print("engine batch rep cleanup_ms keys/s keys/cycle ping_p95_us ping_samples index_key_capacity_bytes")
    for engine in ENGINES:
        for batch in (16, 128, 512):
            samples = []
            for rep in range(1, 4):
                sample = trial(engine, interval=10, batch=batch, measure=True)
                samples.append(sample)
                elapsed, rate, effective, p95, count, index_bytes = sample
                print(f"{engine} {batch} {rep} {elapsed:.2f} {rate:.1f} {effective:.2f} {p95:.2f} {count} {index_bytes}", flush=True)
            medians = tuple(statistics.median(row[i] for row in samples) for i in range(4))
            print(f"{engine} {batch} median {medians[0]:.2f} {medians[1]:.1f} {medians[2]:.2f} {medians[3]:.2f}", flush=True)


if __name__ == "__main__":
    main()
