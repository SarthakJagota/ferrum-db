"""Matched FerrumDB and Redis runs on one Linux host. Standard library only.

Collect, then derive the summary from the recorded rows:

    python3 -B benchmarks/redis_comparison.py --ferrumdb PATH --redis-server PATH --load PATH --out DIR
    python3 -B benchmarks/redis_comparison.py --summarize DIR

--load is the network_benchmark example. It drives every server with the same
bytes and checks every reply. Each run gets a fresh server on 127.0.0.1.
"""
import argparse
import csv
import json
import os
import platform
import socket
import subprocess
import tempfile
import time
from collections import defaultdict
from contextlib import contextmanager
from pathlib import Path
from statistics import median
from typing import NamedTuple

from network_runner import server as ferrumdb_server
from process_sample import snapshot
from tail_runner import append, parse

SERVERS = ("ferrumdb-mutex", "ferrumdb-dedicated", "redis", "redis-io4")
FIELDS = ("throughput", "p50_us", "p99_us", "server_cores")
MEMORY = 1024**3
WARMUP, KEYS = 2000, 2000


class Case(NamedTuple):
    workload: str
    clients: int
    depth: int
    size: int
    fsync: str


CASES = [Case(w, c, d, 128, "off") for w in ("get", "set", "shared") for c in (1, 8, 32) for d in (1, 16)]
CASES += [Case(w, 8, 1, 16384, "off") for w in ("get", "set")]
CASES += [Case("set", 8, 1, 128, policy) for policy in ("everysec", "always")]


def warmup(case):
    # Synchronous writes are slow and the client allows 30 seconds to prepare.
    return 100 if case.fsync == "always" else WARMUP


def matrix(reps):
    for rep in range(1, reps + 1):
        for index, case in enumerate(CASES):
            # Rotate the order so that no server always runs first.
            shift = (rep + index) % len(SERVERS)
            for name in SERVERS[shift:] + SERVERS[:shift]:
                yield rep, name, case


@contextmanager
def redis_server(binary, io_threads, fsync, directory):
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    command = [binary, "--port", str(port), "--bind", "127.0.0.1", "--dir", directory, "--save", "",
               "--maxmemory", str(MEMORY), "--maxmemory-policy", "noeviction", "--io-threads", str(io_threads),
               "--appendonly", "no" if fsync == "off" else "yes", "--auto-aof-rewrite-percentage", "0"]
    if fsync != "off":
        command += ["--appendfsync", fsync]
    process = subprocess.Popen(command, stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT)
    try:
        for _ in range(500):
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=2) as client:
                    client.sendall(b"*1\r\n$4\r\nPING\r\n")
                    if client.recv(16) == b"+PONG\r\n":
                        break
            except OSError:
                time.sleep(0.01)
        else:
            raise RuntimeError("Redis did not start")
        yield port, process
    finally:
        process.terminate()
        process.wait(timeout=20)


def start(args, name, case, directory, log):
    if name.startswith("redis"):
        return redis_server(args.redis_server, 4 if name.endswith("io4") else 1, case.fsync, directory)
    options = ["--engine", name.removeprefix("ferrumdb-"), "--maxmemory", str(MEMORY)]
    if case.fsync != "off":
        options += ["--appendonly", "yes", "--aof-file", f"{directory}/run.aof", "--appendfsync", case.fsync]
    return ferrumdb_server(args.ferrumdb, 0, log, options=options)


def measure(args, run, rep, name, case):
    with tempfile.TemporaryDirectory(prefix="ferrumdb-compare-", dir=args.data) as directory, \
            tempfile.TemporaryFile() as log, start(args, name, case, directory, log) as (port, process):
        command = [args.load, "--port", str(port), "--workload", case.workload, "--clients", str(case.clients),
                   "--depth", str(case.depth), "--size", str(case.size), "--warmup", str(warmup(case)),
                   "--keys", str(KEYS),
                   "--duration-ms", str(args.window_ms)]
        # The same key bytes for every server within a repetition.
        env = dict(os.environ, FERRUMDB_BENCH_PREFIX=f"b{rep:016x}:")
        with subprocess.Popen(command, stdout=subprocess.PIPE, text=True, env=env) as load:
            if load.stdout.readline() != "READY\n":
                raise RuntimeError(f"load client failed for {name} {case}")
            time.sleep(0.15)
            began, before = time.monotonic(), snapshot([process.pid])[process.pid][0]
            time.sleep(args.window_ms / 1000 * 0.7)
            cores = (snapshot([process.pid])[process.pid][0] - before) / (time.monotonic() - began)
            output = load.communicate(timeout=60)[0]
        if load.returncode or process.poll() is not None:
            raise RuntimeError(f"failed run {name} {case}")
        data = parse(output.splitlines())
    (elapsed, batches, failed, _), = data["RUN"]
    latency = data["LATENCY"][0]
    if failed or not batches or len(data["WORKER"]) != case.clients:
        raise ValueError("invalid run")
    return dict(run=run, rep=rep, server=name, **case._asdict(), elapsed_ns=elapsed, commands=batches * case.depth,
                throughput=batches * case.depth / elapsed * 1e9, p50_us=latency[3] / 1000, p99_us=latency[6] / 1000,
                max_us=latency[9] / 1000, server_cores=cores)


def collect(args):
    args.out.mkdir(parents=True)  # never mix with an earlier dataset
    version = subprocess.run([args.redis_server, "--version"], capture_output=True, text=True, check=True).stdout
    cpu = next((line.split(":")[1].strip() for line in Path("/proc/cpuinfo").read_text().splitlines()
                if line.startswith("model name")), "unknown")
    info = dict(started=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()), kernel=platform.release(), cpu=cpu,
                logical_processors=os.cpu_count(), redis=version.strip(), ferrumdb=args.label,
                repetitions=args.reps, window_ms=args.window_ms, warmup_commands_per_client=f"{WARMUP}, or 100 with fsync always", keys=KEYS,
                maxmemory=MEMORY, client="same process and binary for all servers, closed loop, loopback, TCP_NODELAY")
    (args.out / "environment.json").write_text(json.dumps(info, indent=2) + "\n", encoding="utf-8")
    runs = list(matrix(args.reps))
    for run, (rep, name, case) in enumerate(runs, 1):
        append(args.out, "runs", [measure(args, run, rep, name, case)])
        if run % 40 == 0:
            print(f"{run}/{len(runs)}", flush=True)


def summarize(directory):
    info = json.loads((directory / "environment.json").read_text(encoding="utf-8"))
    with (directory / "runs.csv").open(encoding="utf-8", newline="") as file:
        rows = list(csv.DictReader(file))
    expected = list(matrix(info["repetitions"]))
    actual = [(int(r["rep"]), r["server"], Case(r["workload"], int(r["clients"]), int(r["depth"]), int(r["size"]),
                                               r["fsync"])) for r in rows]
    if actual != expected:
        raise ValueError("runs.csv does not contain the complete matrix in order")
    cells = defaultdict(lambda: defaultdict(list))
    for (_, name, case), row in zip(actual, rows):
        cells[case][name].append(row)
    summary = []
    for case in CASES:
        for name in SERVERS:
            item = dict(case._asdict(), server=name, repetitions=len(cells[case][name]))
            for field in FIELDS:
                values = [float(r[field]) for r in cells[case][name]]
                item.update({field: median(values), field + "_low": min(values), field + "_high": max(values)})
            # Compare within each repetition, then take the median.
            for other in ("redis", "redis-io4"):
                ratios = [float(a["throughput"]) / float(b["throughput"])
                          for a, b in zip(cells[case][name], cells[case][other])]
                item[f"ratio_to_{other.replace('-', '_')}"] = median(ratios)
            summary.append({k: round(v, 3) if isinstance(v, float) else v for k, v in item.items()})
    with (directory / "summary.csv").open("w", encoding="utf-8", newline="") as file:
        writer = csv.DictWriter(file, fieldnames=list(summary[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(summary)
    return summary


def table(summary, value):
    lines = ["| Workload | " + " | ".join(SERVERS) + " |", "| --- |" + " ---: |" * len(SERVERS)]
    for i in range(0, len(summary), len(SERVERS)):
        cells = summary[i:i + len(SERVERS)]
        c = cells[0]
        label = f"{c['workload'].replace('shared', 'incr one key').upper()}, {c['clients']} clients, depth {c['depth']}"
        label += f", {c['size'] // 1024} KiB" if c["size"] > 128 else ""
        label += f", fsync {c['fsync']}" if c["fsync"] != "off" else ""
        lines.append(f"| {label.replace(' 1 clients', ' 1 client')} | " + " | ".join(value(x) for x in cells) + " |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--summarize", type=Path)
    for name in ("--ferrumdb", "--redis-server", "--load"):
        parser.add_argument(name)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--data", help="directory for journals, on the disk to be measured")
    parser.add_argument("--label", default="", help="FerrumDB version text for environment.json")
    parser.add_argument("--reps", type=int, default=5)
    parser.add_argument("--window-ms", type=int, default=700)
    args = parser.parse_args()
    if not args.summarize:
        if not (args.ferrumdb and args.redis_server and args.load and args.out):
            parser.error("collection needs --ferrumdb, --redis-server, --load and --out")
        collect(args)
    summary = summarize(args.summarize or args.out)
    print("Median commands per second\n\n" + table(summary, lambda r: f"{r['throughput']:,.0f}"))
    print("\nMedian p99 batch latency in microseconds\n\n" + table(summary, lambda r: f"{r['p99_us']:,.0f}"))
    print("\nMedian server processor cores in use\n\n" + table(summary, lambda r: f"{r['server_cores']:.1f}"))


if __name__ == "__main__":
    main()
