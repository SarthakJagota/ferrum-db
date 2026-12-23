"""Demonstrate AOF recovery or compare its sync policies on private servers."""

import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import queue
import statistics
import subprocess
from tempfile import TemporaryDirectory
import threading
import time

from active_expiration import ENGINES, connect
from database_client import read_reply
from resp2_client import request

ROOT = Path(__file__).resolve().parents[1]
TARGET = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")).resolve()
LIMIT = 10


def server_args(engine, directory, policy, recovery, expiry_interval=None):
    binary = TARGET / "release" / ("ferrumdb.exe" if os.name == "nt" else "ferrumdb")
    if not binary.is_file():
        raise RuntimeError("Build FerrumDB first with cargo build --release")
    args = [binary, "--port", "0", "--engine", engine, "--interactive"]
    if engine == "dedicated":
        args += ["--queue-capacity", "1"]
    if expiry_interval is not None:
        args += ["--expiry-interval-ms", str(expiry_interval)]
    if policy != "disabled":
        args += ["--appendonly", "yes", "--aof-file", directory / "restart.aof",
                 "--appendfsync", policy, "--aof-recovery", recovery]

    return args


@contextmanager
def server(engine, directory, policy, *, recovery="strict", crash=False, expiry_interval=None,
           options=()):
    args = [*server_args(engine, directory, policy, recovery, expiry_interval), *options]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          cwd=directory, text=True,
                          creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) as child:
        startup = queue.Queue()

        def read_startup():
            for _ in range(2):
                startup.put(child.stdout.readline().strip())

        monitor = threading.Thread(target=read_startup, daemon=True)
        monitor.start()
        try:
            banner, address = startup.get(timeout=LIMIT), startup.get(timeout=LIMIT)
            prefix = "Listening on 127.0.0.1:"
            if not banner.startswith("FerrumDB v") or not address.startswith(prefix):
                raise RuntimeError(f"unexpected startup {banner!r}, {address!r}")
            yield ("127.0.0.1", int(address.removeprefix(prefix)))
            if crash:
                child.kill()
                child.wait(timeout=LIMIT)
                return
            child.stdin.write("shutdown\n")
            child.stdin.flush()
            code = child.wait(timeout=LIMIT)
            outcome = child.stdout.readline().strip()
            if code or not outcome.startswith("Shutdown graceful "):
                raise RuntimeError(f"shutdown failed ({code}): {outcome}, {child.stderr.read()}")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=LIMIT)
            monitor.join(timeout=LIMIT)


def expect(client, label, expected, *parts):
    reply = client.call(*parts)
    if reply != expected:
        raise AssertionError(f"{label}: expected {expected!r}, received {reply!r}")
    print(f"{label} -> {reply!r}")


def describe(client):
    stats = client.info(b"PERSISTENCE")
    print("INFO PERSISTENCE -> " + ", ".join(f"{k}={v}" for k, v in stats.items()))
    return stats


def demonstrate(engine, directory):
    with server(engine, directory, "always") as endpoint, connect(endpoint) as client:
        print(engine, "initial server")
        expect(client, "SET name Sarthak", "+OK", b"SET", b"name", b"Sarthak")
        for counter in range(1, 4):
            expect(client, "INCR counter", counter, b"INCR", b"counter")
        expect(client, "SET binary fixture", "+OK", b"SET", b"\0\xff", b"\0\r\n\xff")
        expect(client, "SET persistent", "+OK", b"SET", b"persistent", b"keep")
        expect(client, "SET volatile PX 60000", "+OK", b"SET", b"volatile", b"ttl", b"PX", b"60000")
        prior_ttl = client.call(b"PTTL", b"volatile")
        print(f"PTTL before shutdown -> {prior_ttl!r}")
        expect(client, "SET deletion fixture", "+OK", b"SET", b"deleted", b"gone")
        expect(client, "DEL deletion fixture", 1, b"DEL", b"deleted")
        first = describe(client)
    print(engine, "graceful shutdown completed")

    with server(engine, directory, "always") as endpoint, connect(endpoint) as client:
        print(engine, "restarted")
        for label, key, expected in [
            ("GET name", b"name", b"Sarthak"),
            ("GET counter", b"counter", b"3"),
            ("GET binary", b"\0\xff", b"\0\r\n\xff"),
            ("GET persistent", b"persistent", b"keep"),
            ("GET deleted", b"deleted", None),
        ]:
            expect(client, label, expected, b"GET", key)
        expect(client, "PTTL persistent", -1, b"PTTL", b"persistent")
        remaining = client.call(b"PTTL", b"volatile")
        print(f"PTTL after restart -> {remaining!r}")
        if not 0 < remaining <= prior_ttl <= 60_000:
            raise AssertionError("restart changed the absolute deadline")
        recovered = describe(client)
        if (recovered["ferrumdb_aof_replayed_records"] != first["ferrumdb_aof_records_written"]
                or recovered["aof_current_size"] != first["aof_current_size"]
                or recovered["ferrumdb_aof_records_written"] != "0"):
            raise AssertionError("replay length or record accounting mismatch")
    print(engine, "restart server shut down gracefully")


def measure(engine, directory, policy, operations):
    with server(engine, directory, policy) as endpoint, connect(endpoint) as client:
        request_bytes = request(b"SET", b"bench", b"x" * 128)
        for _ in range(10):
            if client.call(b"SET", b"bench", b"x" * 128) != "+OK":
                raise RuntimeError("SET warmup failed")
        initial = client.info(b"PERSISTENCE")
        latencies = []
        start = time.perf_counter_ns()
        for _ in range(operations):
            began = time.perf_counter_ns()
            client.connection.sendall(request_bytes)
            if read_reply(client.reader) != "+OK":
                raise RuntimeError("SET trial failed")
            latencies.append(time.perf_counter_ns() - began)
        elapsed = time.perf_counter_ns() - start
        final = client.info(b"PERSISTENCE")
        growth = int(final["aof_current_size"]) - int(initial["aof_current_size"])
        actual_policy = final["ferrumdb_aof_fsync_policy"]
        if actual_policy != policy or (growth > 0) != (policy != "disabled"):
            raise AssertionError(f"unexpected policy/growth {actual_policy} / {growth}")
        latencies.sort()
        return (operations * 1e9 / elapsed,
                *(latencies[(percent * operations - 1) // 100] / 1000 for percent in (50, 95, 99)),
                growth)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--measure", action="store_true", help="run three matched trials per policy and engine")
    options = parser.parse_args()
    TARGET.mkdir(parents=True, exist_ok=True)
    if not options.measure:
        for engine in ENGINES:
            with TemporaryDirectory(prefix="ferrum-aof-", dir=TARGET) as directory:
                demonstrate(engine, Path(directory))
        return

    policies = ("disabled", "no", "always")
    rows = {(engine, policy): [] for engine in ENGINES for policy in policies}
    operations = 250
    print("engine policy trial SET/s p50_us p95_us p99_us journal_growth_bytes", flush=True)
    for trial in range(3):
        order = policies[trial:] + policies[:trial]
        for engine in (ENGINES if trial % 2 == 0 else ENGINES[::-1]):
            for policy in order:
                with TemporaryDirectory(prefix="ferrum-aof-", dir=TARGET) as directory:
                    sample = measure(engine, Path(directory), policy, operations)
                rows[engine, policy].append(sample)
                print(engine, policy, trial + 1, *(f"{v:.2f}" for v in sample[:4]), sample[4], flush=True)
    for (engine, policy), samples in rows.items():
        print(engine, policy, "median",
              *(f"{statistics.median(row[i] for row in samples):.2f}" for i in range(4)),
              statistics.median(row[4] for row in samples), flush=True)


if __name__ == "__main__":
    main()
