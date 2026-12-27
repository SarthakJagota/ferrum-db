"""Compare eviction policies on a deterministic cache-aside workload.

Each request GETs a key. A miss loads the value from a pretend origin and SETs
it with a fixed absolute deadline. The same trace and options always produce
the same counts, on either engine. Standard library only.
"""

import argparse
from collections import Counter
from itertools import accumulate
from pathlib import Path
import random
from tempfile import TemporaryDirectory

from active_expiration import ENGINES, connect
from persistence import TARGET, server

POLICIES = ("noeviction", "allkeys-lru", "allkeys-lfu", "volatile-ttl")
WORKLOADS = ("zipf", "scan", "shift")
OOM = "-OOM command not allowed when used memory > 'maxmemory'."
# Far enough ahead that nothing expires during a run (year 2100).
DEADLINE_MS = 4_102_444_800_000
# Room for four entries of one key byte and one value byte.
SMALL_TRACE = "AABACBADAEAFABGA"


def zipf(rng, keys, requests, exponent, offset=0):
    weights = accumulate(1 / rank ** exponent for rank in range(1, keys + 1))
    ranks = rng.choices(range(keys), cum_weights=list(weights), k=requests)
    return [f"key:{offset + rank:06d}".encode() for rank in ranks]


def make_trace(workload, keys, requests, exponent, seed):
    rng = random.Random(seed)
    if workload == "zipf":
        return zipf(rng, keys, requests, exponent)
    if workload == "shift":
        # Halfway through, the popular keys are replaced by unrelated ones.
        half = requests // 2
        return (zipf(rng, keys, half, exponent)
                + zipf(rng, keys, requests - half, exponent, offset=keys))
    # Every tenth of the trace ends with a burst of keys used exactly once.
    trace, burst = [], requests // 40
    for part in range(10):
        trace += zipf(rng, keys, requests // 10 - burst, exponent)
        trace += [f"one:{part * burst + n:06d}".encode() for n in range(burst)]
    return trace


def deadline(key):
    # The TTL knows nothing about popularity. It only varies by key.
    return DEADLINE_MS + sum(byte * 31 ** i for i, byte in enumerate(key)) % 1_000_003


def replay(client, trace, value, budget):
    counts = Counter()
    for key in trace:
        stored = client.call(b"GET", key)
        if stored is not None:
            if stored != value:
                raise AssertionError(f"wrong value for {key!r}")
            counts["hits"] += 1
            continue
        reply = client.call(b"SET", key, value, b"PXAT", str(deadline(key)).encode())
        if reply == OOM:
            counts["rejected"] += 1
        elif reply != "+OK":
            raise AssertionError(f"unexpected SET reply {reply!r}")
    memory, stats = client.info(b"MEMORY"), client.info(b"STATS")
    result = {
        "hits": counts["hits"],
        "misses": len(trace) - counts["hits"],
        "hit_rate": counts["hits"] / len(trace),
        "evicted": int(stats["evicted_keys"]),
        "rejected": counts["rejected"],
        "accounted": int(memory["ferrumdb_accounted_memory_bytes"]),
        "peak": int(memory["ferrumdb_peak_dataset_bytes"]),
        "index_keys": int(stats["ferrumdb_eviction_index_entries"]),
    }
    if (result["peak"] > budget or int(stats["expired_keys"])
            or int(memory["ferrumdb_memory_rejections"]) != result["rejected"]):
        raise AssertionError(f"inconsistent accounting: {result}")
    return result


def run(engine, policy, trace, value, budget):
    options = ("--maxmemory", str(budget), "--maxmemory-policy", policy)
    with TemporaryDirectory(prefix="ferrum-cache-demo-", dir=TARGET) as directory:
        with server(engine, Path(directory), "disabled", options=options) as endpoint:
            with connect(endpoint) as client:
                return replay(client, trace, value, budget)


def compare(name, trace, value, budget, policies, engines):
    print(f"\n{name}: requests={len(trace)} distinct_keys={len(set(trace))} maxmemory={budget}")
    print("policy        hits  misses  hit_rate  evicted  rejected  accounted_B  peak_B  index_keys")
    for policy in policies:
        results = [run(engine, policy, trace, value, budget) for engine in engines]
        if any(result != results[0] for result in results):
            raise AssertionError(f"engines disagree for {policy}: {results}")
        r = results[0]
        print(f"{policy:12} {r['hits']:5} {r['misses']:7} {r['hit_rate']:9.2%} {r['evicted']:8} "
              f"{r['rejected']:9} {r['accounted']:12} {r['peak']:7} {r['index_keys']:11}", flush=True)
    print(f"identical on: {', '.join(engines)}")


def positive(text):
    number = int(text)
    if number <= 0:
        raise argparse.ArgumentTypeError("must be positive")
    return number


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--workload", choices=WORKLOADS, action="append", help="default: all three")
    parser.add_argument("--policy", choices=POLICIES, action="append", help="default: all four")
    parser.add_argument("--engine", choices=ENGINES, action="append", help="default: both, compared")
    parser.add_argument("--keys", type=positive, default=1000, help="popular key count")
    parser.add_argument("--requests", type=positive, default=10_000)
    parser.add_argument("--cached", type=positive, default=100, help="entries that fit in the budget")
    parser.add_argument("--value-size", type=positive, default=100)
    parser.add_argument("--exponent", type=float, default=1.0, help="Zipf skew, 0 for uniform")
    parser.add_argument("--seed", type=int, default=9)
    options = parser.parse_args()
    if options.requests < 40:
        parser.error("--requests must be at least 40")
    TARGET.mkdir(parents=True, exist_ok=True)
    policies, engines = options.policy or POLICIES, options.engine or ENGINES

    compare(f"small trace {SMALL_TRACE}", [bytes([c]) for c in SMALL_TRACE.encode()],
            b"v", 8, policies, engines)
    value = b"x" * options.value_size
    budget = options.cached * (len(b"key:000000") + options.value_size)
    for workload in options.workload or WORKLOADS:
        trace = make_trace(workload, options.keys, options.requests, options.exponent, options.seed)
        compare(f"{workload} seed={options.seed}", trace, value, budget, policies, engines)


if __name__ == "__main__":
    main()
