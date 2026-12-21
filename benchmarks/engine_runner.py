"""Fresh paired release runs. See docs/execution-engines.md for the timing boundaries."""
import argparse
import json
import os
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path
from typing import NamedTuple

import network_runner as base
import tail_runner as tail
from process_sample import cpu_clock

STAGES = ("submission", "residence", "execution", "delivery", "roundtrip")
WORK = ("ping", "get", "set", "shared", "independent", "read-heavy")
CAPACITIES = (1, 8, 32, 128, 1024)
WARM = 200


class Case(NamedTuple):
    rep: int
    kind: str
    workload: str
    clients: int
    depth: int
    rate: int
    window_ms: int
    engine: str
    capacity: int


def matrix(smoke):
    for rep in range(1, 2 if smoke else 4):
        def pair(kind, work, n, index, depth=1, rate=0):
            engines = ("mutex", "dedicated")
            if (rep + index) % 2 == 0:
                engines = engines[::-1]
            for engine in engines:
                ms = 5000 if n == 64 else 3000
                yield Case(rep, kind, work, n, depth, rate, 250 if smoke else ms,
                           engine, 1024 if engine == "dedicated" else 0)

        for i, n in enumerate((8,) if smoke else (1, 8, 16, 32, 64)):
            for j, work in enumerate(WORK):
                yield from pair("primary", work, n, i+j)
        # Depth one reuses the corresponding primary pair.
        for j, work in enumerate(("get", "shared")):
            for i, depth in enumerate((4,) if smoke else (4, 16, 64)):
                yield from pair("pipeline", work, 8, i+j, depth=depth)
        for i, rate in enumerate((50000,) if smoke else (25000, 50000, 100000)):
            yield from pair("arrival", "get", 8, i, rate=rate)
        for n in ((8,) if smoke else (32, 64)):
            for work in (("get",) if smoke else ("get", "shared")):
                for capacity in ((1, 1024) if smoke else CAPACITIES[rep-1:]+CAPACITIES[:rep-1]):
                    yield Case(rep, "queue", work, n, 1, 0, 250 if smoke else 3000,
                               "dedicated", capacity)


def load(cmd, server, seed):
    # Whole invocation avoids relying on a timer thread being scheduled mid-run.
    env = dict(os.environ, FERRUMDB_BENCH_PREFIX=f"b{seed:016x}:")
    env.pop("FERRUMDB_SAMPLE_FILE", None)
    cpu = dict(cpu_seconds=None, server_cores=None, client_cores=None)
    with ExitStack() as stack:
        if os.name == "nt":
            service = stack.enter_context(cpu_clock(server.pid))
            before = service()
        start = time.monotonic()
        with subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True, env=env,
                              creationflags=base.HIDDEN) as child:
            try:
                if os.name == "nt":
                    client = stack.enter_context(cpu_clock(child.pid))
                output, _ = child.communicate(timeout=65)
                elapsed = time.monotonic() - start
                if os.name == "nt":
                    cpu.update(cpu_seconds=elapsed, server_cores=(service()-before)/elapsed,
                               client_cores=client()/elapsed)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=5)
            if child.returncode or server.poll() is not None or not output.startswith("READY\n"):
                raise RuntimeError(f"failed comparison {cmd} {output[-500:]}")
    return tail.parse(output.splitlines()[1:]), cpu


def summarize(run, case, data, cpu, log):
    (elapsed, batches, failed, drain), = data["RUN"]
    count = batches * case.depth
    offered = case.rate * case.window_ms // 1000 if case.rate else count
    if (not count or failed or count > offered or elapsed < case.window_ms * 1_000_000
            or drain > case.clients):
        raise ValueError("invalid run totals")
    seconds = elapsed / 1e9
    workers = []
    ports = set()
    for i, port, done, errors, avg, p99, peak, gap, launch in data["WORKER"]:
        if i != len(workers) or port in ports or errors:
            raise ValueError("invalid worker results")
        ports.add(port)
        workers.append(dict(run=run, worker=i, port=port, completed=done*case.depth,
                            failed=errors, mean_ns=avg, p99_ns=p99, max_ns=peak,
                            gap_ns=gap, launch_ns=launch))
    counts = [w["completed"] for w in workers]
    if len(ports) != case.clients or sum(counts) != count:
        raise ValueError("worker totals disagree")
    row = dict(run=run, timestamp=base.now(), **case._asdict(), elapsed_ns=elapsed,
               batches=batches, draining_batches=drain, completed=count, failed=failed,
               offered=offered, missed=offered-count, throughput=count/seconds,
               **tail.fairness(counts, seconds), gap_ns=max(w["gap_ns"] for w in workers), **cpu)
    for name, label in [("LATENCY", ""), ("DISPATCH", "delay_"), ("ARRIVAL", "arrival_")]:
        values = data[name][0] if not label or case.rate else [None]*10+[[]]
        row.update({label+k+"_ns": v for k, v in zip(tail.METRICS, values[:-1], strict=True)})
        if not label:
            row.update({f"gt_{us}us": v for us, v in zip(tail.THRESHOLDS, values[-1], strict=True)})
    if set(log) - {"QUEUE", "ABANDONED"} or (log and case.kind != "queue"):
        raise ValueError("unexpected server diagnostics")
    row.update(saturated=None, abandoned=None)
    for stage in STAGES:
        row[stage+"_ns"] = row[stage+"_max_ns"] = None
    if case.kind == "queue":
        # Exclude the setup/control connection by matching ephemeral worker ports.
        by_port = {p: (n, full, sums, peaks) for p, n, full, sums, peaks in log["QUEUE"]}
        timings = []
        for worker in workers:
            if worker["completed"]:
                item = by_port[worker["port"]]
                if item[0] != worker["completed"] or not 0 <= item[1] <= item[0]:
                    raise ValueError("queue count mismatch")
                timings.append(item)
        row.update(saturated=sum(t[1] for t in timings), abandoned=sum(v[0] for v in log["ABANDONED"]))
        for i, stage in enumerate(STAGES):
            row[stage+"_ns"] = sum(t[2][i] for t in timings) / count
            row[stage+"_max_ns"] = max(t[3][i] for t in timings)
    return row, workers


def execute(directory, out, run, case, seed):
    options = ["--engine", case.engine]
    if case.capacity:
        options += ["--queue-capacity", str(case.capacity)]
    variant = "trace" if case.kind == "queue" else "plain"
    with tempfile.TemporaryFile() as log:
        with base.server(directory/(variant+base.EXE), WARM, log, options=options) as (port, server):
            cmd = [directory/("load"+base.EXE), "--port", str(port), "--clients", str(case.clients),
                   "--workload", case.workload, "--duration-ms", str(case.window_ms),
                   "--warmup", str(WARM), "--depth", str(case.depth), "--rate", str(case.rate),
                   "--seed", str(seed), "--keys", "10000", "--size", "64"]
            data, cpu = load(cmd, server, seed)
        log.seek(0)
        row, workers = summarize(run, case, data, cpu, tail.parse(log.read().decode().splitlines()))
    tail.append(out, "workers", workers)
    tail.append(out, "runs", [row])
    print(run, tuple(case), round(row["throughput"]), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--mode", choices=("smoke", "full"), default="smoke")
    parser.add_argument("--seed", type=int, default=314159)
    args = parser.parse_args()
    if not 0 <= args.seed < 2**64:
        parser.error("invalid seed")
    smoke = args.mode == "smoke"
    args.reps = 1 if smoke else 3
    args.seconds = None
    args.output.mkdir(parents=True, exist_ok=False)
    env = base.environment(args)
    env.update(server="127.0.0.1:0, thread per connection, selected engine, TCP_NODELAY off",
               feature="lock-metrics only for queue sweep", warmup=WARM, keys=10000, value_bytes=64,
               windows_ms=sorted({case.window_ms for case in matrix(smoke)}),
               cpu_method="whole invocation GetProcessTimes" if os.name == "nt" else "unavailable")
    (args.output/"environment.json").write_text(json.dumps(env, indent=2)+"\n", encoding="utf-8")
    base.TARGET.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=base.TARGET) as temp:
        directory = Path(temp)
        base.build(directory)
        for run, case in enumerate(matrix(smoke), 1):
            execute(directory, args.output, run, case, args.seed)


if __name__ == "__main__":
    main()
