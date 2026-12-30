"""Matched before-and-after release runs of two source versions. See docs/performance.md."""
import argparse
import hashlib
import io
import json
import re
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path
from typing import NamedTuple

import engine_runner as engines
import network_runner as base
import tail_runner as tail

WORKTREE = "WORKTREE"
VERSIONS = ("before", "after")
HARNESS = {"src/server/hot_paths.rs": "src/server.rs",
           "src/persistence/codec/hot_paths.rs": "src/persistence/codec.rs"}
TTL = 600_000
# 10,000 keys of 24 bytes with 64-byte values hold 880,000 logical bytes.
FITS = ("--maxmemory", "2000000", "--maxmemory-policy")
EVICTS = ("--maxmemory", "440000", "--maxmemory-policy")


class Scenario(NamedTuple):
    group: str
    workload: str
    engine: str = "mutex"
    clients: int = 8
    depth: int = 1
    ttl: int = 0
    size: int = 64
    keys: int = 10000
    warmup: int = 200
    options: tuple = ()
    fsync: str = ""


def aof(policy, **changes):
    # Every synchronous write waits for the disk, so prepare fewer of them.
    small = dict(keys=200, warmup=16) if policy == "always" else {}
    return Scenario("persistence", "set", fsync=policy, **{**small, **changes})


SCENARIOS = {
    "get": Scenario("single", "get"),
    "set": Scenario("single", "set"),
    "get c32": Scenario("single", "get", clients=32),
    "get dedicated": Scenario("single", "get", engine="dedicated"),
    "set dedicated": Scenario("single", "set", engine="dedicated"),
    "get d4": Scenario("pipeline", "get", depth=4),
    "get d16": Scenario("pipeline", "get", depth=16),
    "get d64": Scenario("pipeline", "get", depth=64),
    "set d16": Scenario("pipeline", "set", depth=16),
    "incr d16": Scenario("pipeline", "shared", depth=16),
    "get d16 dedicated": Scenario("pipeline", "get", engine="dedicated", depth=16),
    "set d16 dedicated": Scenario("pipeline", "set", engine="dedicated", depth=16),
    "get volatile": Scenario("expiration", "get", ttl=TTL),
    "set volatile": Scenario("expiration", "set", ttl=TTL),
    "get volatile d16": Scenario("expiration", "get", ttl=TTL, depth=16),
    "set volatile d16": Scenario("expiration", "set", ttl=TTL, depth=16),
    "get budget lru d16": Scenario("memory", "get", depth=16, options=(*FITS, "allkeys-lru")),
    "set budget lru d16": Scenario("memory", "set", depth=16, options=(*FITS, "allkeys-lru")),
    "set evicting lru d16": Scenario("memory", "set", depth=16, options=(*EVICTS, "allkeys-lru")),
    "set evicting lfu d16": Scenario("memory", "set", depth=16, options=(*EVICTS, "allkeys-lfu")),
    "set evicting ttl d16": Scenario("memory", "set", ttl=TTL, depth=16,
                                     options=(*EVICTS, "volatile-ttl")),
    "set aof no": aof("no"),
    "set aof everysec": aof("everysec"),
    "set aof always": aof("always"),
    "set aof no d16": aof("no", depth=16),
    "set aof always d16": aof("always", depth=16),
    "set aof no 16KiB": aof("no", size=16384, keys=500, warmup=50),
    "set aof everysec dedicated": aof("everysec", engine="dedicated"),
}
SMOKE = ("get", "set d16", "set volatile d16", "set aof no")


class Case(NamedTuple):
    """The fields that engine_runner.summarize expects, plus the version."""
    rep: int
    kind: str
    version: str
    workload: str
    engine: str
    clients: int
    depth: int
    rate: int
    window_ms: int


def matrix(names, reps, window_ms):
    """Finish all scenarios in one repetition before the next. Alternate the order."""
    for rep in range(1, reps + 1):
        for index, name in enumerate(names):
            s = SCENARIOS[name]
            order = VERSIONS if (rep + index) % 2 else VERSIONS[::-1]
            for version in order:
                yield Case(rep, name, version, s.workload, s.engine, s.clients, s.depth, 0, window_ms)


def digest(*paths):
    value = hashlib.sha256()
    for path in paths:
        value.update(path.read_bytes())
    return value.hexdigest()


def source(revision, directory):
    """Export a commit without touching the working tree. Add the timing harness if missing."""
    if revision == WORKTREE:
        return base.ROOT
    data = subprocess.check_output(["git", "archive", "--format=tar", revision], cwd=base.ROOT,
                                   creationflags=base.HIDDEN)
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        archive.extractall(directory, filter="data")
    for name, parent in HARNESS.items():
        path = directory / name
        if not path.exists():
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes((base.ROOT / name).read_bytes())
            with (directory / parent).open("a", encoding="utf-8") as file:
                file.write("\n#[cfg(test)]\nmod hot_paths;\n")
    return directory


def build(version, revision, directory):
    tree = source(revision, directory / (version + "-source"))
    # One target directory per version. A shared one could reuse the wrong build.
    target = base.TARGET / "final" / (revision if revision != WORKTREE else "worktree")
    cargo = ["cargo", "--locked", "--config", "profile.release.debug=false"]
    subprocess.run([*cargo, "build", "--release", "--bin", "ferrumdb", "--target-dir", target],
                   cwd=tree, check=True)
    messages = subprocess.check_output(
        [*cargo, "test", "--release", "--lib", "--no-run", "--message-format=json",
         "--target-dir", target], cwd=tree, text=True, encoding="utf-8")
    harness, = {m["executable"] for m in map(json.loads, messages.splitlines()) if m.get("executable")}
    # shutil.copy keeps the execute permission that Linux needs.
    shutil.copy(target / "release" / ("ferrumdb" + base.EXE), directory / (version + base.EXE))
    shutil.copy(harness, directory / (version + "-hot" + base.EXE))


def build_load(directory):
    # Both versions face the same client binary, always from the working tree.
    target = base.TARGET / "final" / "worktree"
    subprocess.run(["cargo", "build", "--locked", "--release", "--example", "network_benchmark",
                    "--target-dir", target], cwd=base.ROOT, check=True)
    shutil.copy(target / "release" / "examples" / ("network_benchmark" + base.EXE),
                directory / ("load" + base.EXE))


def parse_hot(output):
    rows = []
    # The test runner can print its own prefix on the first line of a test.
    for stage, size, *values in re.findall(
            r"HOT (\w+),(\d+),([\d.]+),([\d.]+),([\d.]+)", output):
        median, low, high = map(float, values)
        if not 0 < low <= median <= high:
            raise ValueError(f"invalid timing for {stage}")
        rows.append(dict(stage=stage, size=int(size), median_ns=median, low_ns=low, high_ns=high))
    if len({(r["stage"], r["size"]) for r in rows}) != len(rows) or not rows:
        raise ValueError("missing or repeated stage timings")
    return rows


def hot(directory, version, rep):
    result = subprocess.run([directory / (version + "-hot" + base.EXE), "hot_paths", "--ignored",
                             "--nocapture", "--test-threads=1"], capture_output=True, text=True,
                            timeout=120, cwd=directory, creationflags=base.HIDDEN)
    if result.returncode:
        raise RuntimeError(f"stage timings failed\n{result.stdout}\n{result.stderr}")
    return [dict(rep=rep, version=version, **row) for row in parse_hot(result.stdout)]


def closed_loop(row):
    """Drop queue and arrival columns by name. A blank value elsewhere, such as the
    worker ratio when one connection was starved, must keep its place in the CSV."""
    unused = ("delay_", "arrival_", "saturated", "abandoned", *engines.STAGES)
    return {k: v for k, v in row.items() if not k.startswith(unused)}


def execute(directory, out, run, case, seed):
    s = SCENARIOS[case.kind]
    options = ["--engine", s.engine, *s.options]
    with tempfile.TemporaryDirectory(dir=directory) as scratch, tempfile.TemporaryFile() as log:
        if s.fsync:
            options += ["--appendonly", "yes", "--appendfsync", s.fsync,
                        "--aof-file", str(Path(scratch) / "journal.aof")]
        with base.server(directory / (case.version + base.EXE), 0, log, options=options) as (port, server):
            cmd = [directory / ("load" + base.EXE), "--port", str(port), "--clients", str(s.clients),
                   "--workload", s.workload, "--duration-ms", str(case.window_ms),
                   "--warmup", str(s.warmup), "--depth", str(s.depth), "--seed", str(seed),
                   "--keys", str(s.keys), "--size", str(s.size), "--ttl-ms", str(s.ttl)]
            data, cpu = engines.load(cmd, server, seed)
        log.seek(0)
        row, workers = engines.summarize(run, case, data, cpu, tail.parse(log.read().decode().splitlines()))
    row = closed_loop(row)
    tail.append(out, "workers", workers)
    tail.append(out, "runs", [row])
    print(run, case.rep, case.kind, case.version, round(row["throughput"]), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", required=True, type=Path, help="new directory only")
    parser.add_argument("--before", required=True, help="a commit")
    parser.add_argument("--after", default=WORKTREE, help="a commit, or the working tree by default")
    parser.add_argument("--reps", type=int, default=5)
    parser.add_argument("--window-ms", type=int, default=1000)
    parser.add_argument("--only", nargs="+", choices=SCENARIOS, default=list(SCENARIOS))
    parser.add_argument("--smoke", action="store_true", help="one short repetition of four scenarios")
    parser.add_argument("--seed", type=int, default=314159)
    args = parser.parse_args()
    if args.smoke:
        args.reps, args.window_ms, args.only = 1, 250, list(SMOKE)
    if not 1 <= args.reps <= 20 or not 100 <= args.window_ms <= 30000 or not 0 <= args.seed < 2**64:
        parser.error("invalid repetitions, window or seed")
    revisions = {}
    for version in VERSIONS:
        name = getattr(args, version)
        revisions[version] = name if name == WORKTREE else base.command("git", "rev-parse", name + "^{commit}")
    args.output.mkdir(parents=True, exist_ok=False)
    args.mode, args.seconds = "smoke" if args.smoke else "full", None
    env = base.environment(args)
    env.update(server="127.0.0.1:0, thread per connection, default features",
               feature="none", revisions=revisions, window_ms=args.window_ms, scenarios=args.only)
    base.TARGET.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=base.TARGET) as temp:
        directory = Path(temp)
        for version, revision in revisions.items():
            build(version, revision, directory)
        build_load(directory)
        env["sha256"] = {name: digest(directory / (name + base.EXE)) for name in (*VERSIONS, "load")}
        env["source_sha256"] = digest(*sorted((base.ROOT / "src").rglob("*.rs")))
        (args.output / "environment.json").write_text(json.dumps(env, indent=2) + "\n", encoding="utf-8")
        for rep in range(1, args.reps + 1):
            for version in VERSIONS if rep % 2 else VERSIONS[::-1]:
                tail.append(args.output, "stages", hot(directory, version, rep))
        for run, case in enumerate(matrix(args.only, args.reps, args.window_ms), 1):
            execute(directory, args.output, run, case, args.seed)


if __name__ == "__main__":
    main()
