"""Validate and publish matched engine measurements without modifying raw data."""
import argparse
import csv
import json
import math
from collections import defaultdict
from pathlib import Path
from statistics import median

from engine_runner import Case, STAGES, WORK, matrix
from tail_report import chart, index, read
from tail_runner import fairness

NAMES = dict(ping="PING", get="GET", set="SET", shared="Shared INCR",
             independent="Independent INCR", **{"read-heavy": "90% GET / 10% SET"})
ENGINES = ("mutex", "dedicated")
DIMENSIONS = ("kind", "workload", "clients", "depth", "rate", "window_ms")
LATENCIES = ("mean_ns", "p50_ns", "p95_ns", "p99_ns", "p999_ns", "p9999_ns", "max_ns")
FIELDS = ("throughput", *LATENCIES, "gt_1000us", "gt_10000us", "gt_100000us",
          "jain", "gap_ns", "server_cores", "client_cores", "completed", "failed",
          "missed", "delay_p99_ns", "arrival_p99_ns", "saturated", "abandoned",
          *(stage+"_ns" for stage in STAGES))


def change(baseline, candidate, reduction=False):
    if not baseline or candidate is None:
        return None
    return (candidate - baseline) * (-100 if reduction else 100) / baseline


def validate(rows, workers, smoke):
    expected = list(matrix(smoke))
    if len(rows) != len(expected) or set(workers) != set(range(1, len(rows)+1)):
        raise ValueError("incomplete comparison")
    for i, (r, case) in enumerate(zip(rows, expected), 1):
        group = workers[i]
        completed = r["completed"]
        counts = [w["completed"] for w in group]
        seconds = r["elapsed_ns"]/1e9
        if (Case(*(r[k] for k in Case._fields)) != case or i != r["run"]
                or not completed or r["failed"] or completed != r["batches"]*case.depth
                or completed + r["missed"] != r["offered"] or r["missed"] < 0
                or (case.rate and r["offered"] != case.rate * case.window_ms // 1000)
                or (not case.rate and r["missed"])
                or r["draining_batches"] > case.clients or seconds < case.window_ms/1000
                or not math.isclose(r["throughput"], completed/seconds)):
            raise ValueError(f"bad run {i}")
        if (sum(counts) != completed or any(w["failed"] for w in group)
                or sorted(w["worker"] for w in group) != list(range(case.clients))
                or len({w["port"] for w in group}) != case.clients
                or r["gap_ns"] != max(w["gap_ns"] for w in group)
                or not math.isclose(fairness(counts, seconds)["jain"], r["jain"], abs_tol=1e-9)):
            raise ValueError(f"bad workers {i}")
        if (not 0 <= r["gt_100000us"] <= r["gt_10000us"] <= r["gt_1000us"] <= r["batches"]
                or any(r[a] > r[b] for a, b in zip(LATENCIES[1:], LATENCIES[2:]))):
            raise ValueError(f"bad latency {i}")
        if case.kind == "queue":
            if (not 0 <= r["saturated"] <= completed or r["abandoned"]
                    or any(not 0 <= r[s+"_ns"] <= r[s+"_max_ns"] for s in STAGES)):
                raise ValueError(f"bad queue measurements {i}")


def write(path, rows):
    with path.open("w", newline="", encoding="utf-8") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def summarize(rows):
    groups = defaultdict(list)
    for r in rows:
        groups[tuple(r[k] for k in (*DIMENSIONS, "engine", "capacity"))].append(r)
    summary, paired = [], defaultdict(dict)
    for key, group in sorted(groups.items()):
        item = dict(zip((*DIMENSIONS, "engine", "capacity"), key))
        item["repetitions"] = len(group)
        for field in FIELDS:
            vs = [r[field] for r in group]
            for label, func in (("", median), ("_low", min), ("_high", max)):
                item[field+label] = func(vs) if None not in vs else None
        summary.append(item)
        if item["kind"] != "queue":
            paired[key[:-2]][item["engine"]] = item
    comparisons = []
    for key, engines in paired.items():
        a, b = (engines[e] for e in ENGINES)
        item = dict(zip(DIMENSIONS, key))
        for field in FIELDS:
            if field in ("saturated", "abandoned") or field.removesuffix("_ns") in STAGES:
                continue
            reduction = field.endswith("_ns")
            item["mutex_"+field] = a[field]
            item["dedicated_"+field] = b[field]
            item[field+("_reduction_pct" if reduction else "_change_pct")] = change(
                a[field], b[field], reduction)
        comparisons.append(item)
    return summary, comparisons


def panels(path, charts):
    # Keep the Phase 6C plotting scale and whisker convention across panels.
    height = 540 * ((len(charts)+1)//2)
    svg = [f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2000 {height}">']
    for i, content in enumerate(charts):
        place = f'<svg x="{1000*(i%2)}" y="{540*(i//2)}" width="1000" height="540"'
        svg.append(content.replace("<svg ", place+" ", 1))
    path.write_text("\n".join(svg)+"</svg>\n", encoding="utf-8")


def plots(path, rows):
    files = []

    def draw(data, dimension, field, scale, title, note, unit, axis, log=False):
        labels = sorted({r[dimension] for r in data})
        series = {}
        for engine in ENGINES:
            subset = [r for r in data if r["engine"] == engine]
            if subset:
                series[engine.capitalize()] = [[r[field]/scale for r in subset if r[dimension] == x]
                                               for x in labels]
        return chart(None, title, note, labels, series, unit, axis=axis, log=log)

    def save(name, charts):
        files.append(f"[{name.replace('_',' ')}]({name}.svg)")
        panels(path/(name+".svg"), charts)

    primary = [r for r in rows if r["kind"] == "primary"]
    metrics = [
        ("throughput", "Throughput", "commands/s", 1),
        ("p99_ns", "p99", "µs", 1000),
        ("p999_ns", "p99.9", "µs", 1000),
        ("p9999_ns", "p99.99", "µs", 1000),
        ("jain", "Worker fairness", "Jain index", 1),
        ("gap_ns", "Longest progress gap", "ms", 1e6),
    ]
    if all(r["server_cores"] is not None and r["client_cores"] is not None for r in primary):
        metrics += [(name+"_cores", name.capitalize()+" CPU", "core equivalents", 1)
                    for name in ("server", "client")]
    for field, title, unit, scale in metrics:
        charts = []
        for work in WORK:
            note = "Depth 1 · loopback · "
            note += ("10,000 keys × 64 B" if work in ("get", "set", "read-heavy") else
                     {"ping": "no payload", "shared": "one key", "independent": "one key per worker"}[work])
            if field.endswith("_cores"):
                note += " · whole client invocation"
            charts.append(draw([r for r in primary if r["workload"] == work], "clients",
                               field, scale, title+" · "+NAMES[work], note, unit,
                               "Concurrent clients", field.endswith("_ns")))
        save(field.removesuffix("_ns"), charts)

    charts = []
    for work in ("get", "shared"):
        subset = [r for r in rows if r["kind"] in ("primary", "pipeline")
                  and r["clients"] == 8 and r["workload"] == work]
        for field, scale, title, unit in [("throughput", 1, "Throughput", "commands/s"),
                                          ("p99_ns", 1000, "Batch p99", "µs")]:
            charts.append(draw(subset, "depth", field, scale, title+" · "+NAMES[work],
                               "8 clients · 10,000 keys × 64 B for GET · one counter for INCR",
                               unit, "Pipeline depth", field == "p99_ns"))
    save("pipeline", charts)
    for field, title, unit, scale in [
            ("throughput", "Throughput", "commands/s", 1),
            ("p9999_ns", "p99.99", "µs", 1000),
            ("submission_ns", "Mean submission", "µs", 1000),
            ("residence_ns", "Observable mean residence", "µs", 1000)]:
        charts = []
        queue = [r for r in rows if r["kind"] == "queue"]
        for work, n in sorted({(r["workload"], r["clients"]) for r in queue}):
            charts.append(draw([r for r in queue if r["workload"] == work and r["clients"] == n],
                               "capacity", field, scale, f"{title} · {NAMES[work]} · {n} clients",
                               "Instrumented · depth 1 · 10,000 keys × 64 B for GET · one counter for INCR",
                               unit, "Inbox capacity (messages)", field.endswith("_ns")))
        save("queue_"+field.removesuffix("_ns"), charts)
    return " · ".join(files)

def number(value, places=1, scale=1):
    return "—" if value is None else f"{value/scale:,.{places}f}"


def table(lines, headers):
    lines += ["", "| "+" | ".join(headers)+" |", "| "+" | ".join(["---"]*len(headers))+" |"]


def record(lines, *values):
    lines.append("| "+" | ".join(map(str, values))+" |")


def report(path, rows, summary, pairs, links, env):
    primary = [r for r in summary if r["kind"] == "primary"]
    primary.sort(key=lambda r: (WORK.index(r["workload"]), r["clients"], r["engine"] != "mutex"))
    lines = [
        "# Execution engine comparison", "",
        f"{len(rows)} {env['mode']} runs on {env['cpu']}, {env['os']}. "
        f"{sum(r['completed'] for r in rows):,} completed commands, "
        f"{sum(r['failed'] for r in rows):,} failed, {sum(r['missed'] for r in rows):,} missed slots.",
        "", "[Method and interpretation](../../../docs/execution-engines.md) · "
        "[Environment](environment.json) · [Runs](runs.csv) · [Workers](workers.csv) · "
        "[Medians and ranges](summary.csv) · [Absolute and percentage comparisons](comparisons.csv)",
        "", links, "",
        f"Each row summarizes {env['repetitions']} repetition(s). Values are medians of run statistics. "
        "Ranges and chart whiskers show the minimum and maximum across runs. "
        "Within a run, percentiles use the nearest rank over all workers combined. "
        "Each chart panel scales independently. Durations include wall-clock scheduling delays.",
        "", "## Matched primary runs", "",
        "Each cell gives mutex / dedicated. Parentheses show the percentage change in throughput "
        "or reduction in latency relative to mutex. Negative means worse. An em dash marks unavailable "
        "values or a zero denominator. Both engines use the ordinary release build.",
    ]
    table(lines, ["Workload", "Clients", "Commands/s", "p99 µs", "p99.9 ms", "p99.99 ms"])
    for p in pairs:
        if p["kind"] != "primary":
            continue

        def cell(field, scale, places):
            a, b = (number(p[e+"_"+field], places, scale) for e in ENGINES)
            suffix = "_reduction_pct" if field.endswith("_ns") else "_change_pct"
            v = p[field+suffix]
            delta = "—" if v is None else f"{v:+.1f}%"
            return f"{a} / {b} ({delta})"

        record(lines, NAMES[p["workload"]], p["clients"], cell("throughput", 1, 0),
               cell("p99_ns", 1000, 1), cell("p999_ns", 1e6, 3), cell("p9999_ns", 1e6, 3))

    lines += ["", "## Primary distributions", "",
              "Latency is in µs through p99 and ms thereafter. Peak is the largest observation across all runs."]
    table(lines, ["Workload", "Clients", "Engine", "Commands/s range", "Mean", "p50", "p95",
                  "p99", "p99.9", "p99.99", "Median max", "Peak"])
    for r in primary:
        record(lines, NAMES[r["workload"]], r["clients"], r["engine"],
               number(r["throughput_low"], 0)+"–"+number(r["throughput_high"], 0),
               *(number(r[k], 1, 1000) for k in LATENCIES[:4]),
               *(number(r[k], 3, 1e6) for k in (*LATENCIES[4:], "max_ns_high")))

    lines += ["", "## Worker progress and CPU", "",
              "Counts above each threshold are per-run medians. Gap includes the edges of the measurement "
              "window and final drain. CPU is in whole-invocation core equivalents."]
    table(lines, ["Workload", "Clients", "Engine", ">1 ms", ">10 ms", ">100 ms",
                  "Jain", "Gap ms", "Worst gap ms", "Server CPU", "Client CPU"])
    for r in primary:
        record(lines, NAMES[r["workload"]], r["clients"], r["engine"],
               *(r[f"gt_{us}us"] for us in (1000, 10000, 100000)), number(r["jain"], 5),
               number(r["gap_ns"], 3, 1e6), number(r["gap_ns_high"], 3, 1e6),
               number(r["server_cores"], 2), number(r["client_cores"], 2))

    lines += ["", "## Dedicated queue sweep", "",
              "Only this sweep uses instrumentation. Each stage is a per-request mean in µs. "
              "Residence is a lower bound. Full counts initial submission attempts that found no space."]
    table(lines, ["Workload", "Clients", "Slots", "Commands/s", "p99 µs", "p99.9 ms", "p99.99 ms",
                  "Jain", "Full", "Abandoned", "Submit", "Residence", "Execute", "Deliver", "Round trip"])
    for r in summary:
        if r["kind"] == "queue":
            record(lines, NAMES[r["workload"]], r["clients"], r["capacity"], number(r["throughput"], 0),
                   number(r["p99_ns"], 1, 1000), number(r["p999_ns"], 3, 1e6),
                   number(r["p9999_ns"], 3, 1e6), number(r["jain"], 5), r["saturated"], r["abandoned"],
                   *(number(r[s+"_ns"], 3, 1000) for s in STAGES))

    lines += ["", "## Pipelines at eight clients", "",
              "Depth one reuses primary runs. One sample spans writing and validating the whole batch."]
    table(lines, ["Workload", "Depth", "Engine", "Commands/s", "Batch p50 µs", "Batch p99 µs",
                  "Batch p99.9 ms", "Batch p99.99 ms"])
    for r in sorted(summary, key=lambda x: (x["workload"], x["depth"], x["engine"] != "mutex")):
        if r["kind"] in ("primary", "pipeline") and r["clients"] == 8 and r["workload"] in ("get", "shared"):
            record(lines, NAMES[r["workload"]], r["depth"], r["engine"], number(r["throughput"], 0),
                   number(r["p50_ns"], 1, 1000), number(r["p99_ns"], 1, 1000),
                   number(r["p999_ns"], 3, 1e6), number(r["p9999_ns"], 3, 1e6))

    lines += ["", "## Fixed arrivals at eight GET clients", "",
              "Rates and p99 values are medians. Completed, missed and errors are sums across repetitions. "
              "Dispatch delay, dispatch-to-reply and schedule-to-reply only cover dispatched slots."]
    table(lines, ["Offered/s", "Engine", "Achieved/s", "Completed", "Missed", "Errors",
                  "Delay p99 µs", "After dispatch p99 µs", "After schedule p99 µs"])
    for r in summary:
        if r["kind"] == "arrival":
            group = [v for v in rows if v["rate"] == r["rate"] and v["engine"] == r["engine"]]
            record(lines, r["rate"], r["engine"], number(r["throughput"], 0),
                   *(sum(v[k] for v in group) for k in ("completed", "missed", "failed")),
                   *(number(r[k+"p99_ns"], 1, 1000) for k in ("delay_", "", "arrival_")))
    (path/"report.md").write_text("\n".join(lines)+"\n", encoding="utf-8")


def generate(path):
    env = json.loads((path/"environment.json").read_text(encoding="utf-8"))
    rows = read(path, "runs")
    validate(rows, index(read(path, "workers")), env["mode"] == "smoke")
    summary, pairs = summarize(rows)
    write(path/"summary.csv", summary)
    write(path/"comparisons.csv", pairs)
    report(path, rows, summary, pairs, plots(path, rows), env)
    print(f"Validated {len(rows)} runs, {len(summary)} groups, {len(pairs)} matched pairs")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    generate(parser.parse_args().directory)
