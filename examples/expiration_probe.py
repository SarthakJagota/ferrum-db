"""Small repeated RESP2 expiration measurements on private release servers."""

import statistics
import time

from active_expiration import ENGINES, PAYLOAD, connect, server
from database_client import read_reply
from resp2_client import request

CONTROLS = 4096
CASES = ("persistent_get", "volatile_get", "active_get", "replace_deadline")
WINDOW_NS = 600_000_000


def percentile(samples, percent):
    return samples[(percent * len(samples) - 1) // 100] / 1000


def trial(engine, case):
    with server(engine, interval=10, batch=32) as address, connect(address) as client:
        current_ms = time.time_ns() // 1_000_000
        due = str(current_ms + 1200).encode()
        live = b"30000"
        plain = case == "persistent_get"
        active = case == "active_get"
        background = () if plain else ((b"PXAT", due) if active else (b"PX", live))
        probe = b"probe"
        fixture = [(b"SET", f"fixture:{i:04d}".encode(), PAYLOAD, *background)
                   for i in range(CONTROLS)]
        fixture.append((b"SET", probe, PAYLOAD, *((b"PX", live) if not plain else ())))
        client.write_all(fixture)
        if client.call(b"DBSIZE") != CONTROLS + 1:
            raise RuntimeError("fixture expired before the measurement window")
        if active:
            limit = time.monotonic() + 6
            while not int(client.info(b"STATS")["ferrumdb_active_expirations"]):
                if time.monotonic() > limit:
                    raise TimeoutError("active cleanup did not start")
                time.sleep(.005)

        before = client.info(b"STATS")
        replace = case == "replace_deadline"
        expected = 1 if replace else PAYLOAD
        wire = ([request(b"PEXPIRE", probe, b"40000"), request(b"PEXPIRE", probe, b"45000")]
                if replace else [request(b"GET", probe)] * 2)
        samples = []
        start = time.perf_counter_ns()
        end = start
        while end - start < WINDOW_NS:
            command = wire[len(samples) % 2]
            began = time.perf_counter_ns()
            client.connection.sendall(command)
            actual = read_reply(client.reader)
            end = time.perf_counter_ns()
            if actual != expected:
                raise RuntimeError(f"{engine} {case} returned {actual!r}")
            samples.append(end - began)

        after = client.info(b"STATS")
        removed = int(after["ferrumdb_active_expirations"]) - int(before["ferrumdb_active_expirations"])
        index = [int(snapshot["ferrumdb_expiration_index_entries"]) for snapshot in (before, after)]
        buffers = [int(snapshot["ferrumdb_expiration_index_key_capacity_bytes"]) for snapshot in (before, after)]
        if active:
            if removed <= 0 or removed != index[0] - index[1] or index[1] <= 1:
                raise RuntimeError("measurement must overlap maintenance with a remaining backlog")
            if int(after["ferrumdb_lazy_expirations"]) != 0:
                raise RuntimeError("foreground traffic reclaimed a fixture")
        else:
            expected_index = 0 if plain else CONTROLS + 1
            if removed or index != [expected_index] * 2:
                raise RuntimeError("unexpected persistent or volatile fixture count")

        samples.sort()
        return (len(samples) * 1e9 / (end - start),
                *(percentile(samples, p) for p in (50, 95, 99)),
                *index, *buffers, removed, len(samples))


def main():
    results = {(engine, case): [] for engine in ENGINES for case in CASES}
    print("engine workload rep ops/s p50_us p95_us p99_us index_before index_after "
          "key_capacity_before key_capacity_after active_removals replies", flush=True)
    for i in range(3):
        offset = 0 if i < 2 else 2
        cases = CASES[offset:] + CASES[:offset]
        engines = ENGINES
        if i % 2:
            engines, cases = engines[::-1], cases[::-1]
        for engine in engines:
            for case in cases:
                row = trial(engine, case)
                results[engine, case].append(row)
                print(engine, case, i + 1, *(f"{v:.2f}" for v in row[:4]), *row[4:], flush=True)
    for (engine, case), rows in results.items():
        medians = [statistics.median(row[i] for row in rows) for i in range(4)]
        print(engine, case, "median", *(f"{v:.2f}" for v in medians), flush=True)


if __name__ == "__main__":
    main()
