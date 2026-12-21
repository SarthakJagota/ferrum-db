"""Build, calibrate and run isolated TCP workloads. Standard library only."""
import argparse
import csv
import datetime
import json
import math
import os
import platform
import queue
import shutil
import subprocess
import tempfile
import threading
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target"
EXE = ".exe" if os.name == "nt" else ""
HIDDEN = getattr(subprocess, "CREATE_NO_WINDOW", 0)
SCALE = (1, 2, 4, 8, 16, 32, 64)
CORE = ("ping", "get", "set", "read-heavy", "balanced", "write-heavy", "shared", "independent")


def command(*args):
    return subprocess.check_output(args, cwd=ROOT, text=True, timeout=20, creationflags=HIDDEN).strip()


def environment(args):
    cpu = platform.processor()
    memory = None
    if os.name == "nt":
        import ctypes
        import winreg
        with winreg.OpenKey(winreg.HKEY_LOCAL_MACHINE,
                            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") as key:
            cpu = winreg.QueryValueEx(key, "ProcessorNameString")[0].strip()
        status = (ctypes.c_ulonglong * 8)()
        status[0] = ctypes.sizeof(status)
        if ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
            memory = status[2] // (1024 * 1024)
    return dict(os=platform.platform(), cpu=cpu, logical_processors=os.cpu_count(),
                available_mib=memory, rustc=command("rustc", "-V"), cargo=command("cargo", "-V"),
                python=platform.python_version(), git=command("git", "rev-parse", "HEAD"),
                dirty=bool(command("git", "status", "--short")), profile="release",
                server="127.0.0.1:0, thread per connection, one mutex, default TCP_NODELAY off",
                client="same host, persistent TCP_NODELAY on, 10 second socket timeouts",
                started_utc=now(), mode=args.mode, repetitions=args.reps, target_seconds=args.seconds,
                seed=args.seed, feature="lock-metrics on traced rows only")


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")


def build(directory):
    # Copy both versions before launching. Restore the ordinary release binary last.
    out = TARGET / "release"
    for traced in (True, False):
        options = ["--features", "lock-metrics"] if traced else ["--example", "network_benchmark"]
        subprocess.run(["cargo", "build", "--locked", "--release", "--target-dir", TARGET,
                        "--bin", "ferrumdb", *options], cwd=ROOT, check=True)
        shutil.copy2(out / ("ferrumdb" + EXE), directory / (("trace" if traced else "plain") + EXE))
    shutil.copy2(out / "examples" / ("network_benchmark" + EXE), directory / ("load" + EXE))


@contextmanager
def server(binary, skip, log, *, extra_env=None, options=()):
    process = subprocess.Popen([binary, "--port", "0", *options], stdout=subprocess.PIPE, stderr=log,
                               text=True, creationflags=HIDDEN,
                               env=dict(os.environ, FERRUMDB_LOCK_SKIP=str(skip), **(extra_env or {})))
    messages = queue.Queue()

    def startup():
        for _ in range(2):
            messages.put(process.stdout.readline().strip())

    reader = threading.Thread(target=startup, daemon=True)
    reader.start()
    try:
        version = messages.get(timeout=10)
        address = messages.get(timeout=10)
        prefix = "Listening on 127.0.0.1:"
        if (not version.startswith("FerrumDB v") or not address.startswith(prefix)
                or process.poll() is not None):
            raise RuntimeError("private server startup failed")
        yield int(address.removeprefix(prefix)), process
    finally:
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
        reader.join(timeout=5)
        process.stdout.close()


def locks(lines, ports, operations):
    rows = [json.loads(line[5:]) for line in lines if line.startswith("LOCK ")]
    data = [r for r in rows if r[0] in ports]
    if (sorted(r[0] for r in data) != sorted(ports)
            or any(r[1] != operations for r in data)):
        raise ValueError("missing or mismatched worker lock counts")
    count = sum(r[1] for r in data)
    metrics = {"acquisitions": count}
    for name, col, hist in (("wait", 2, 6), ("hold", 4, 7)):
        total = sum(r[col] for r in data)
        metrics[name + "_total_ns"] = total
        metrics[name + "_mean_ns"] = round(total / count, 3)
        metrics[name + "_max_ns"] = max(r[col + 1] for r in data)
        bins = [sum(group) for group in zip(*(r[hist] for r in data), strict=True)]
        if len(bins) != 32 or sum(bins) != count:
            raise ValueError("invalid histogram")
        for p in (50, 95, 99):
            idx = next(i for i in range(32) if sum(bins[:i+1])*100 >= p*count)
            metrics[f"{name}_p{p}_upper_ns"] = 2**idx if idx < 31 else metrics[name+"_max_ns"]
    return metrics


def run(directory, spec, n, seed, warm, traced=False):
    work, clients, size, depth = spec
    keys = min(10000, 8388608 // size)
    binary = directory / (("trace" if traced else "plain") + EXE)
    with tempfile.TemporaryFile() as log:
        with server(binary, warm, log) as (port, process):
            result = subprocess.run(
                [directory / ("load" + EXE), "--port", str(port), "--workload", work,
                 "--clients", str(clients), "--operations", str(n), "--warmup", str(warm),
                 "--keys", str(keys), "--size", str(size), "--depth", str(depth), "--seed", str(seed)],
                text=True, capture_output=True, timeout=90, creationflags=HIDDEN)
            if result.returncode or process.poll() is not None:
                raise RuntimeError(f"{spec} failed\n{result.stdout}\n{result.stderr}")
        log.seek(0)
        lines = log.read().decode().splitlines()
    row, = csv.DictReader(result.stdout.splitlines())
    ports = [int(p) for p in row.pop("ports").split("|")]
    if (len(set(ports)) != clients or int(row["successful"]) != clients*n
            or int(row["completed"]) != clients*n or int(row["failed"]) or int(row["unfinished"])
            or int(row["batches"]) != clients*math.ceil(n/depth)):
        raise ValueError(f"workload validation failed {row}")
    if any(not line.startswith("LOCK ") for line in lines):
        raise ValueError(f"server diagnostic {lines[:2]}")
    if traced:
        row.update(locks(lines, ports, n))
    return dict(timestamp=now(), traced=int(traced), **row)


def scenarios(mode):
    if mode == "confirm":
        for depth in (1, 4, 16, 64):
            yield ("shared", 8, 64, depth), False
        return
    if mode == "smoke":
        for work in (*CORE, "mget", "mset"):
            yield (work, 4, 64, 4), work in ("shared", "get")
        return
    for clients in SCALE:
        for work in CORE:
            yield (work, clients, 64, 1), work in ("get", "shared")
    for clients in (1, 8, 32):
        for size in (16, 256, 1024, 4096, 16384, 65536):
            for work in ("get", "set"):
                yield (work, clients, size, 1), False
    for depth in (4, 16, 64):
        for work in ("get", "set", "shared"):
            yield (work, 8, 64, depth), False
    for work in ("mget", "mset"):
        yield (work, 8, 64, 1), False


def write_row(file, record):
    extra = ["acquisitions"] + [f"{name}_{measure}_ns" for name in ("wait", "hold")
                                for measure in ("total", "mean", "max", "p50_upper", "p95_upper", "p99_upper")]
    fields = [k for k in record if k not in extra] + extra
    writer = csv.DictWriter(file, fieldnames=fields, lineterminator="\n")
    if file.tell() == 0:
        writer.writeheader()
    writer.writerow(record)
    file.flush()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", choices=["smoke", "full", "confirm"], default="smoke")
    parser.add_argument("--output", type=Path, required=True, help="new directory only")
    parser.add_argument("--seed", type=int, default=314159)
    parser.add_argument("--reps", type=int)
    parser.add_argument("--seconds", type=float, default=1.25)
    args = parser.parse_args()
    if args.reps is None:
        args.reps = {"smoke": 1, "full": 3, "confirm": 5}[args.mode]
    if args.reps < 1 or not 0.1 <= args.seconds <= 30 or not 0 <= args.seed < 2**64:
        parser.error("invalid repetitions, seed or target duration")
    out = args.output
    out.mkdir(parents=True, exist_ok=False)
    env = environment(args)
    if args.mode != "full":
        env["target_seconds"] = None
    (out / "environment.json").write_text(json.dumps(env, indent=2)+"\n", encoding="utf-8")
    TARGET.mkdir(exist_ok=True)
    with (tempfile.TemporaryDirectory(dir=TARGET) as tmp,
          (out / "raw.csv").open("x", newline="") as raw):
        directory = Path(tmp)
        build(directory)
        for spec, compare in scenarios(args.mode):
            _, clients, size, depth = spec
            unit = math.lcm(depth, 10)
            warm = max(depth*2, min(200, 1048576//size, 1600//clients))
            n = 80
            if args.mode == "confirm":
                # The initial deep INCR pilots underestimated the required work.
                n = {1: 24000, 4: 32000, 16: 40000, 64: 40000}[depth]
            elif args.mode == "full":
                pilot = max(unit, min(12000, 32000000//size)//clients//unit*unit)
                trial = run(directory, spec, pilot, args.seed, warm)
                with (out / "calibration.csv").open("a", newline="") as pilots:
                    write_row(pilots, trial)
                estimate = float(trial["commands_s"]) * args.seconds / clients
                n = max(unit, min(4000000//clients-warm, round(estimate/unit)*unit)//unit*unit)
            for rep in range(1, args.reps+1):
                variants = [False, True] if compare else [False]
                if rep % 2 == 0:
                    variants.reverse()
                for traced in variants:
                    row = run(directory, spec, n, args.seed, warm, traced)
                    write_row(raw, dict(rep=rep, **row))
                    print(spec, rep, int(traced), row["commands_s"], row["elapsed_ns"], flush=True)


if __name__ == "__main__":
    main()
