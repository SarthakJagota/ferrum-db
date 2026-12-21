"""Collect isolated depth-one measurements. Use a new output directory per run."""
import argparse
import csv
import json
import os
import queue
import shutil
import struct
import subprocess
import tempfile
import threading
import time
from collections import defaultdict
from pathlib import Path
from statistics import fmean, median, pstdev

import network_runner as base
from process_sample import cpu_clock, snapshot

CLIENTS = (1, 4, 8, 12, 16, 32, 64)
CONTROLS = (8, 32, 64)
WORKLOADS = ("ping", "get", "shared", "independent")
THRESHOLDS = (100, 500, 1000, 5000, 10000, 50000, 100000, 250000, 500000)
LOCK_CUTS = (100, 1000, 5000, 10000, 50000, 100000)
METRICS = ("min", "mean", "sd", "p50", "p90", "p95", "p99", "p999", "p9999", "max")
RECORD = struct.Struct("<QQQ")


def fairness(counts, seconds):
    rates = [x/seconds for x in counts]
    squares = sum(x*x for x in counts)
    avg = fmean(rates) if rates else 0
    sd = pstdev(rates) if rates else 0
    return dict(min_s=min(rates, default=0), max_s=max(rates, default=0),
                median_s=median(rates) if rates else 0, sd_s=sd, cv=sd/avg if avg else None,
                ratio=max(rates)/min(rates) if rates and min(rates) else None,
                jain=sum(counts)**2/(len(counts)*squares) if squares else None)


def matrix(smoke):
    for rep in range(1, 2 if smoke else 4):
        for n in ((8,) if smoke else CLIENTS):
            for work in WORKLOADS:
                variants = ["plain"]
                if work == "get" and n in CONTROLS:
                    variants += ["trace", "nodelay"]
                    variants = variants[rep-1:] + variants[:rep-1]
                for variant in variants:
                    seconds = 6 if n == 64 and work == "get" else 3
                    yield rep, n, work, variant, 0, 300 if smoke else seconds*1000
        for rate in (25000, 50000, 100000):
            yield rep, 8, "get", "plain", rate, 300 if smoke else 3000


def append(out, name, rows):
    if not rows:
        return
    path = out / (name+".csv")
    with path.open("a", newline="") as file:
        writer = csv.DictWriter(file, fieldnames=list(rows[0]), lineterminator="\n")
        if file.tell() == 0:
            writer.writeheader()
        for row in rows:
            writer.writerow({k: round(v, 9) if isinstance(v, float) else v for k, v in row.items()})


def parse(lines):
    records = defaultdict(list)
    for line in lines:
        kind, body = line.split(" ", 1)
        records[kind].append(json.loads(body))
    return records


def load(cmd, server, path, ms):
    options = dict(stdout=subprocess.PIPE, text=True, creationflags=base.HIDDEN,
                   env=dict(os.environ, FERRUMDB_SAMPLE_FILE=str(path)))
    with subprocess.Popen(cmd, **options) as process:
        first = queue.Queue()
        reader = threading.Thread(target=lambda: first.put(process.stdout.readline()), daemon=True)
        reader.start()
        try:
            if first.get(timeout=35).strip() != "READY":
                raise RuntimeError("client failed during preparation")
            reader.join(timeout=2)
            cpu = dict(server_threads=None, client_threads=None, server_cores=None,
                       client_cores=None, cpu_interval_s=None)
            if ms >= 2000:
                pids = [server.pid, process.pid]
                time.sleep(.4)
                start = time.monotonic()
                before = snapshot(pids)
                time.sleep(ms/1000-.65)
                after = snapshot(pids)
                elapsed = time.monotonic()-start
                if before and after:
                    cpu["cpu_interval_s"] = elapsed
                    for name, pid in zip(("server", "client"), pids):
                        cpu[name+"_cores"] = (after[pid][0]-before[pid][0])/elapsed
                        cpu[name+"_threads"] = before[pid][1]
            output, _ = process.communicate(timeout=40)
            if process.returncode or server.poll() is not None:
                raise RuntimeError(f"failed workload {cmd[3:]} {output[-500:]}")
            return parse(output.splitlines()), cpu
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=5)
            reader.join(timeout=5)


def sample(file, offset, seq):
    file.seek((offset+seq-1)*RECORD.size)
    due, sent, done = RECORD.unpack(file.read(RECORD.size))
    return dict(due_ns=due, sent_ns=sent, done_ns=done, latency_ns=done-sent,
                delay_ns=sent-due, arrival_ns=done-due)


def aggregate_locks(server, workers, ports, run, file):
    summaries = {p: data for p, *data in server["LOCK"]}
    tails = {p: data for p, *data in server["TAIL"]}
    bins = [0]*32
    events = []
    for port, (worker, _) in ports.items():
        row = workers[worker]
        n, total, maximum, held, peak, hist, hold_hist = summaries.get(port, [0]*5+[[0]*32]*2)
        if n != row["completed"] or sum(hist) != n or sum(hold_hist) != n:
            raise ValueError("worker acquisition count mismatch")
        eligible, cuts = tails[port]
        row.update(acquisitions=n, wait_total_ns=total, wait_max_ns=maximum,
                   hold_total_ns=held, hold_max_ns=peak, eligible=eligible, retained=0)
        row.update({f"wait_gt_{us}us": v for us, v in zip(LOCK_CUTS, cuts, strict=True)})
        bins = [a+b for a,b in zip(bins, hist, strict=True)]
    seen = set()
    for port, seq, at, wait, hold, cmd in server["EVENT"]:
        if port not in ports:
            continue  # dataset and control traffic
        worker, offset = ports[port]
        if (port, seq) in seen or not 1 <= seq <= workers[worker]["completed"] or cmd != "GET":
            raise ValueError("event has no unique matching GET")
        seen.add((port,seq))
        workers[worker]["retained"] += 1
        timing = sample(file, offset, seq)
        residual = timing["latency_ns"]-wait-hold
        if residual < 0:
            raise ValueError("inconsistent client and server interval")
        events.append(dict(run=run, worker=worker, seq=seq, command=cmd, server_start_ns=at,
                           wait_ns=wait, hold_ns=hold, residual_ns=residual, **timing))
    if any(w["retained"] != min(w["eligible"],128) for w in workers):
        raise ValueError("missing lock events")
    return events, bins


def summarize(out, run, spec, threshold, data, cpu, server, path):
    rep, n, work, variant, rate, ms = spec
    (elapsed, count, failed, draining), = data["RUN"]
    offered = rate*ms//1000 if rate else count
    if not count or count > offered or failed or elapsed < ms*1000000 or draining > n:
        raise ValueError("invalid run totals")
    secs = elapsed/1e9
    row = dict(run=run, timestamp=base.now(), rep=rep, clients=n, workload=work,
               variant=variant, rate=rate, window_ms=ms, elapsed_ns=elapsed, samples=count,
               failed=failed, offered=offered, dropped=offered-count, outstanding_at_deadline=draining,
               throughput=count/secs, **cpu)
    for name, label in [("LATENCY",""),("DISPATCH","delay_"),("ARRIVAL","arrival_")]:
        values = data[name][0] if data[name] else [None]*10+[[]]
        row.update({label+k+"_ns": v for k,v in zip(METRICS, values[:-1], strict=True)})
        if not label:
            for us, hits in zip(THRESHOLDS,values[-1],strict=True):
                row[f"gt_{us}us"] = hits
                row[f"pct_{us}us"] = 100*hits/count
    workers, ports, arrivals = [], {}, []
    offset = 0
    with path.open("rb") as file:
        for worker, port, done, errors, avg, p99, peak, gap, launch in data["WORKER"]:
            if worker != len(workers) or port in ports or errors:
                raise ValueError("invalid worker")
            ports[port]=(worker,offset)
            workers.append(dict(run=run, worker=worker, completed=done, failed=errors, commands_s=done/secs,
                                mean_ns=avg, p99_ns=p99, max_ns=peak, gap_ns=gap, launch_ns=launch))
            if rate and done:
                for seq in sorted({1,done//2+1,done}):
                    arrivals.append(dict(run=run,worker=worker,seq=seq,**sample(file,offset,seq)))
            offset += done
        if len(ports)!=n or offset!=count or path.stat().st_size!=count*RECORD.size:
            raise ValueError("worker count or sample file mismatch")
        row.update(fairness([w["completed"] for w in workers],secs))
        if variant=="trace":
            events, bins = aggregate_locks(server,workers,ports,run,file)
            append(out,"events",events)
            append(out,"locks",workers)
            append(out,"histograms",[dict(run=run,**{f"bin{i}":v for i,v in enumerate(bins)})])
    append(out,"arrivals",arrivals)
    append(out,"workers",[{k:v for k,v in w.items() if k in
           ("run","worker","completed","failed","commands_s","mean_ns","p99_ns","max_ns","gap_ns","launch_ns")} for w in workers])
    append(out,"runs",[row])
    print(run, spec, count, "p99.99 us", row["p9999_ns"]/1000, flush=True)


def execute(directory, out, run, spec, threshold, seed):
    _, n, work, variant, rate, ms = spec
    env = {"FERRUMDB_TAIL_US":str(threshold)} if variant=="trace" else {}
    warm = 200
    path = directory / f"samples-{run}.bin"
    with tempfile.TemporaryFile() as log:
        with base.server(directory/(variant+base.EXE),warm,log,extra_env=env) as (port, process):
            cmd = [directory/("load"+base.EXE),"--port",str(port),"--clients",str(n),
                   "--workload",work,"--duration-ms",str(ms),"--warmup",str(warm),
                   "--rate",str(rate),"--seed",str(seed)]
            data, cpu = load(cmd, process, path, ms)
        log.seek(0)
        server = parse(log.read().decode().splitlines())
        if set(server)-{"LOCK","TAIL","EVENT"}:
            raise RuntimeError("unexpected server output")
    summarize(out,run,spec,threshold,data,cpu,server,path)
    path.unlink()


def cpu_followup(directory, out, seed):
    """Windows whole-client intervals, independent of a sampler waking on time."""
    for n in CLIENTS:
        ms = 6000 if n==64 else 3000
        with tempfile.TemporaryFile() as log, base.server(directory/("plain"+base.EXE),200,log) as (port, server):
            cmd=[directory/("load"+base.EXE),"--port",str(port),"--workload","get","--clients",str(n),
                 "--duration-ms",str(ms),"--warmup","200","--seed",str(seed)]
            with cpu_clock(server.pid) as server_cpu:
                base_time=server_cpu()
                start=time.monotonic()
                with subprocess.Popen(cmd, stdout=subprocess.PIPE, text=True, creationflags=base.HIDDEN) as child:
                    try:
                        with cpu_clock(child.pid) as client_cpu:
                            output,_=child.communicate(timeout=45)
                            elapsed=time.monotonic()-start
                            used=client_cpu()
                            service=server_cpu()-base_time
                    finally:
                        if child.poll() is None:
                            child.kill()
                            child.wait(timeout=5)
                    if child.returncode or server.poll() is not None:
                        raise RuntimeError("CPU follow-up failed")
            data=parse(output.splitlines()[1:])
            (window,count,failed,_),=data["RUN"]
            if failed or not count or len(data["WORKER"])!=n:
                raise ValueError("invalid CPU follow-up")
            row=dict(timestamp=base.now(),clients=n,window_ns=window,completed=count,failed=failed,
                     elapsed_s=elapsed,server_cpu_s=service,client_cpu_s=used,
                     server_cores=service/elapsed,client_cores=used/elapsed)
            append(out,"cpu", [row])
            print(n, count, round(service/elapsed,2), round(used/elapsed,2), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output",required=True,type=Path)
    parser.add_argument("--mode",choices=["smoke","full","cpu"],default="smoke")
    parser.add_argument("--threshold-us",type=int,default=100)
    parser.add_argument("--seed",type=int,default=314159)
    args = parser.parse_args()
    if not 1 <= args.threshold_us <= 10000000 or not 0<=args.seed<2**64:
        parser.error("invalid threshold or seed")
    if args.mode=="cpu" and os.name!="nt":
        parser.error("the whole-process follow-up uses Windows GetProcessTimes")
    args.reps = 3 if args.mode=="full" else 1
    args.seconds = None
    args.output.mkdir(parents=True,exist_ok=False)
    env = base.environment(args)
    env.update(threshold_us=args.threshold_us, warmup_per_worker=200, depth=1, keys=10000,
               value_bytes=64, feature="trace = lock-metrics, nodelay = bench-nodelay",
               windows_ms=sorted({s[-1] for s in matrix(args.mode=="smoke")}))
    (args.output/"environment.json").write_text(json.dumps(env,indent=2)+"\n",encoding="utf-8")
    base.TARGET.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=base.TARGET) as temp:
        directory=Path(temp)
        subprocess.run(["cargo","build","--release","--locked","--target-dir",base.TARGET,
                        "--bin","ferrumdb","--features","bench-nodelay"],cwd=base.ROOT,check=True)
        shutil.copy2(base.TARGET/"release"/("ferrumdb"+base.EXE),directory/("nodelay"+base.EXE))
        base.build(directory)
        if args.mode=="cpu":
            return cpu_followup(directory,args.output,args.seed)
        for run,spec in enumerate(matrix(args.mode=="smoke"),1):
            execute(directory,args.output,run,spec,args.threshold_us,args.seed)


if __name__ == "__main__":
    main()
