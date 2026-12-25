"""Demonstrate noeviction or measure a small release-mode memory-budget workload."""

import argparse
from pathlib import Path
import statistics
from tempfile import TemporaryDirectory
import time

from active_expiration import ENGINES, connect
from database_client import read_reply
from persistence import LIMIT, TARGET, expect, server
from resp2_client import request

OOM = "-OOM command not allowed when used memory > 'maxmemory'."
BUDGETS = (("unlimited", 0), ("enabled", 512), ("rejecting", 131))
TRIALS = 3
WINDOW_NS = 1_000_000_000
VALUE = b"x" * 128


def memory(client, label):
    fields = client.info(b"MEMORY")
    accounted = int(fields["ferrumdb_accounted_memory_bytes"])
    available = int(fields["ferrumdb_available_memory_bytes"])
    rejections = int(fields["ferrumdb_memory_rejections"])
    print(f"{label} -> maxmemory={fields['maxmemory']} policy={fields['maxmemory_policy']} "
          f"accounted={accounted} available={available} rejections={rejections}")
    return accounted, available, rejections


def demonstrate(engine, directory):
    print(engine, flush=True)
    with server(engine, directory, "disabled", expiry_interval=25,
                options=("--maxmemory", "24", "--maxmemory-policy", "noeviction")) as endpoint:
        with connect(endpoint) as client:
            expect(client, "SET a (10 bytes)", "+OK", b"SET", b"a", b"0123456789")
            expect(client, "SET b (10 bytes)", "+OK", b"SET", b"b", b"0123456789")
            assert memory(client, "INFO MEMORY near limit") == (22, 2, 0)
            expect(client, "SET c 1234", OOM, b"SET", b"c", b"1234")
            expect(client, "GET c", None, b"GET", b"c")
            expect(client, "DEL a", 1, b"DEL", b"a")
            expect(client, "SET c after DEL", "+OK", b"SET", b"c", b"1234")
            expect(client, "SET short ttl PX 550", "+OK", b"SET", b"short", b"ttl", b"PX", b"550")
            assert memory(client, "INFO MEMORY at limit") == (24, 0, 1)
            deadline = time.monotonic() + LIMIT
            while int(client.info(b"MEMORY")["ferrumdb_accounted_memory_bytes"]) != 16:
                if time.monotonic() >= deadline:
                    raise AssertionError("due key was not reclaimed")
                time.sleep(.025)
            expect(client, "PTTL short", -2, b"PTTL", b"short")
            assert memory(client, "INFO MEMORY after expiration") == (16, 8, 1)
            expect(client, "SET reuse 123", "+OK", b"SET", b"reuse", b"123")


def run_window(client, wire, response):
    samples = []
    began = time.perf_counter_ns()
    end = began + WINDOW_NS
    while (sent := time.perf_counter_ns()) < end:
        client.connection.sendall(wire)
        if read_reply(client.reader) != response:
            raise AssertionError("benchmark received an unexpected reply")
        samples.append(time.perf_counter_ns() - sent)
    seconds = (time.perf_counter_ns() - began) / 1e9
    samples.sort()
    count = len(samples)
    percentiles = [samples[(p * count - 1) // 100] / 1000 for p in (50, 99)]
    return seconds, count / seconds, *percentiles, count


def measure(directory, budget, reject):
    with server("mutex", directory, "disabled", expiry_interval=0,
                options=("--maxmemory", str(budget))) as endpoint, connect(endpoint) as client:
        if client.call(b"SET", b"hot", VALUE) != "+OK":
            raise AssertionError("benchmark setup failed")
        args = ((b"GET", b"hot"), (b"SET", b"new", VALUE))
        expected = (VALUE, OOM if reject else "+OK")
        for parts, response in zip(args, expected):
            for _ in range(10):
                if client.call(*parts) != response:
                    raise AssertionError("benchmark warmup failed")
        before = client.info(b"MEMORY")
        get = run_window(client, request(*args[0]), expected[0])
        set_ = run_window(client, request(*args[1]), expected[1])
        stats = client.info(b"MEMORY")
        failures = int(stats["ferrumdb_memory_rejections"]) - int(before["ferrumdb_memory_rejections"])
        accounted = int(stats["ferrumdb_accounted_memory_bytes"])
        expected_accounting = (set_[4], 131) if reject else (0, 262)
        if (failures, accounted) != expected_accounting:
            raise AssertionError(f"unexpected benchmark accounting: {failures}, {accounted}")
        return (*get[:4], *set_[:4], failures, accounted)


def row(samples):
    return " ".join(f"{value:.4f}" if i in (0, 4) else f"{value:.2f}" if i < 8 else str(value)
                    for i, value in enumerate(samples))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--measure", action="store_true", help="run three matched trials per budget on the mutex engine")
    options = parser.parse_args()
    TARGET.mkdir(parents=True, exist_ok=True)
    if not options.measure:
        for engine in ENGINES:
            with TemporaryDirectory(prefix="ferrum-memory-demo-", dir=TARGET) as directory:
                demonstrate(engine, Path(directory))
        return

    samples = {name: [] for name, _ in BUDGETS}
    print("mode trial get_seconds GET/s get_p50_us get_p99_us set_seconds SET/s set_p50_us "
          "set_p99_us measured_rejections accounted_B", flush=True)
    for trial in range(TRIALS):
        for name, budget in BUDGETS[trial:] + BUDGETS[:trial]:
            with TemporaryDirectory(prefix="ferrum-memory-bench-", dir=TARGET) as directory:
                result = measure(Path(directory), budget, name == "rejecting")
            samples[name].append(result)
            print(name, trial + 1, row(result), flush=True)
    for name, runs in samples.items():
        print(name, "median", row([statistics.median(column) for column in zip(*runs)]), flush=True)


if __name__ == "__main__":
    main()
