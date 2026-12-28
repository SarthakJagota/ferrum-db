"""Validate matched version runs and derive tables and charts. Raw CSVs are never modified."""
import argparse
import json
import math
from collections import defaultdict
from html import escape
from pathlib import Path
from statistics import median

from engine_report import write
from final_runner import SCENARIOS, VERSIONS, matrix
from tail_report import index, read
from tail_runner import fairness

LATENCIES = ("p50_ns", "p95_ns", "p99_ns", "p999_ns", "p9999_ns", "max_ns")
GROUPS = {"single": "One command per round trip", "pipeline": "Pipelined commands",
          "expiration": "Volatile keys", "memory": "Memory budget and eviction",
          "persistence": "Append-only persistence"}
# Each cost compares two scenarios of the same version.
COSTS = [("Volatile GET, depth 16", "get volatile d16", "get d16"),
         ("Volatile SET, depth 16", "set volatile d16", "set d16"),
         ("Budget with LRU, GET, depth 16", "get budget lru d16", "get d16"),
         ("Budget with LRU, SET, depth 16", "set budget lru d16", "set d16"),
         ("Evicting LRU SET, depth 16", "set evicting lru d16", "set d16"),
         ("Evicting LFU SET, depth 16", "set evicting lfu d16", "set d16"),
         ("Evicting volatile-ttl SET, depth 16", "set evicting ttl d16", "set d16"),
         ("AOF no, SET", "set aof no", "set"),
         ("AOF everysec, SET", "set aof everysec", "set"),
         ("AOF always, SET", "set aof always", "set"),
         ("AOF no, SET, depth 16", "set aof no d16", "set d16"),
         ("Dedicated engine, GET", "get dedicated", "get"),
         ("Dedicated engine, SET", "set dedicated", "set"),
         ("Dedicated engine, GET, depth 16", "get d16 dedicated", "get d16"),
         ("Dedicated engine, SET, depth 16", "set d16 dedicated", "set d16")]
INK, MUTED, GRID, BEFORE, AFTER = "#191919", "#666666", "#e4e4e4", "#257de0", "#f47230"


def validate(runs, workers, env):
    expected = list(matrix(env["scenarios"], env["repetitions"], env["window_ms"]))
    if len(runs) != len(expected) or set(workers) != set(range(1, len(runs) + 1)):
        raise ValueError("incomplete comparison")
    for i, (r, case) in enumerate(zip(runs, expected), 1):
        counts = [w["completed"] for w in workers[i]]
        seconds = r["elapsed_ns"] / 1e9
        ranks = [r[k] for k in LATENCIES]
        if (r["run"] != i or any(r[k] != v for k, v in case._asdict().items())
                or r["failed"] or not r["completed"] or r["completed"] != r["batches"] * case.depth
                or sum(counts) != r["completed"] or len(counts) != case.clients
                or any(w["failed"] for w in workers[i]) or ranks != sorted(ranks)
                or not math.isclose(r["throughput"], r["completed"] / seconds, rel_tol=1e-9)
                or not math.isclose(fairness(counts, seconds)["jain"], r["jain"], abs_tol=1e-8)):
            raise ValueError(f"invalid run {i}")


def compare(rows, key, fields):
    """Pair both versions within each repetition, then summarize across repetitions."""
    groups = defaultdict(lambda: defaultdict(dict))
    for r in rows:
        cell = groups[tuple(r[k] for k in key)][r["version"]]
        if r["rep"] in cell:
            raise ValueError("repeated measurement")
        cell[r["rep"]] = r
    result = []
    for name, versions in groups.items():
        if set(versions) != set(VERSIONS) or versions["before"].keys() != versions["after"].keys():
            raise ValueError(f"unmatched versions for {name}")
        item = dict(zip(key, name), repetitions=len(versions["before"]))
        for field in fields:
            values = {v: [r[field] for _, r in sorted(versions[v].items())] for v in VERSIONS}
            for version, observed in values.items():
                item.update({f"{version}_{field}": median(observed), f"{version}_{field}_low": min(observed),
                             f"{version}_{field}_high": max(observed)})
            ratios = [b / a if a else math.nan for a, b in zip(values["before"], values["after"])]
            item.update({f"ratio_{field}": median(ratios), f"ratio_{field}_low": min(ratios),
                         f"ratio_{field}_high": max(ratios)})
            item[f"separated_{field}"] = int(min(values["before"]) > max(values["after"])
                                             or max(values["before"]) < min(values["after"]))
        result.append(item)
    return result


class Drawing:
    def __init__(self, width, height, title, note):
        self.size, self.title = (width, height), title
        self.parts = [f'<rect width="{width}" height="{height}" fill="#ffffff"/>']
        self.text(24, 34, title, 20, weight=600)
        self.text(24, 58, note, 13, MUTED)

    def text(self, x, y, label, size=13, color=INK, anchor="start", weight=400):
        self.parts.append(f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" fill="{color}" '
                          f'text-anchor="{anchor}" font-weight="{weight}">{escape(str(label))}</text>')

    def line(self, x1, y1, x2, y2, color=GRID, width=1, dash=""):
        extra = f' stroke-dasharray="{dash}"' if dash else ""
        self.parts.append(f'<path d="M{x1:.1f} {y1:.1f}L{x2:.1f} {y2:.1f}" stroke="{color}" '
                          f'stroke-width="{width}" fill="none"{extra}/>')

    def dot(self, x, y, color, tip):
        self.parts.append(f'<circle cx="{x:.1f}" cy="{y:.1f}" r="5" fill="{color}" stroke="#ffffff" '
                          f'stroke-width="2"><title>{escape(tip)}</title></circle>')

    def save(self, path):
        width, height = self.size
        path.write_text(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}" role="img" '
                        f'font-family="Segoe UI, sans-serif"><title>{escape(self.title)}</title>\n'
                        + "\n".join(self.parts) + "\n</svg>\n", encoding="utf-8")


def ticks(low, high):
    """Clean 1-2-5 positions that enclose the data on a logarithmic axis."""
    steps = [m * 10**e for e in range(-4, 10) for m in (1, 2, 5)]
    first = max(i for i, s in enumerate(steps) if s <= low * 1.001)
    last = min(i for i, s in enumerate(steps) if s >= high * .999)
    return steps[first:max(last, first + 1) + 1]


def ratio_chart(path, title, note, rows, panels, label):
    """One row per setting, one panel per metric. A median dot over the range of paired ratios."""
    left, gap, plot = 235, 48, (300 if len(panels) > 1 else 560)
    width = left + len(panels) * (plot + gap) + 60
    height = 118 + 25 * len(rows) + 42
    d = Drawing(width, height, title, note)
    bottom = height - 42
    for i, r in enumerate(rows):
        d.text(left - 14, 122 + 25 * i, label(r), 13, anchor="end")
    for p, (field, name) in enumerate(panels):
        x0 = left + p * (plot + gap)
        axis = ticks(min(.9, *(r[f"ratio_{field}_low"] for r in rows)),
                     max(1.1, *(r[f"ratio_{field}_high"] for r in rows)))
        span = math.log(axis[-1] / axis[0])

        def x(value):
            return x0 + plot * math.log(value / axis[0]) / span
        d.text(x0, 88, name, 13, weight=600)
        # Label outward from 1×, skipping ticks too close to an existing label.
        labelled = []
        for tick in sorted(axis, key=lambda t: abs(math.log(t))):
            d.line(x(tick), 102, x(tick), bottom)
            if all(abs(x(tick) - at) >= 42 for at in labelled):
                labelled.append(x(tick))
                d.text(x(tick), bottom + 18, f"{tick:g}×", 12, MUTED, "middle")
        d.line(x(1), 102, x(1), bottom, MUTED, 1.5, "6 4")
        for i, r in enumerate(rows):
            y = 117 + 25 * i
            low, mid, high = (r[f"ratio_{field}{s}"] for s in ("_low", "", "_high"))
            d.line(x(low), y, x(high), y, AFTER, 2)
            d.dot(x(mid), y, AFTER, f"{label(r)}: {mid:.2f}× ({low:.2f}–{high:.2f}×)")
            if len(panels) == 1:
                d.text(x0 + plot + 14, y + 5, f"{mid:.2f}×", 12)
    d.save(path)


def value_chart(path, title, note, rows, field, scale, unit, label):
    """Before and after medians with the full range of runs, on one linear axis."""
    left, plot = 235, 620
    height = 112 + 38 * len(rows) + 58
    d = Drawing(left + plot + 90, height, title, note)
    top = max(r[f"{v}_{field}_high"] for r in rows for v in VERSIONS) / scale
    step = next(s for s in (m * 10**e for e in range(-3, 9) for m in (1, 2, 5)) if s * 6 >= top)
    count, bottom = math.ceil(top / step), height - 58
    for color, name, at in ((BEFORE, "Before", left), (AFTER, "After", left + 90)):
        d.parts.append(f'<rect x="{at}" y="76" width="12" height="12" rx="3" fill="{color}"/>')
        d.text(at + 18, 87, name)
    for k in range(count + 1):
        x = left + plot * k / count
        d.line(x, 100, x, bottom)
        d.text(x, bottom + 18, f"{step * k:,.6g}", 12, MUTED, "middle")
    d.text(left + plot / 2, bottom + 40, unit, 12, MUTED, "middle")
    for i, r in enumerate(rows):
        y = 106 + 38 * i
        d.text(left - 14, y + 18, label(r), 13, anchor="end")
        for j, (version, color) in enumerate(zip(VERSIONS, (BEFORE, AFTER))):
            low, mid, high = (r[f"{version}_{field}{s}"] / scale for s in ("_low", "", "_high"))
            wide, at = plot * mid / (step * count), y + 14 * j
            r4 = min(4, wide / 2)
            d.parts.append(f'<path d="M{left} {at}h{wide - r4:.1f}q{r4:.1f} 0 {r4:.1f} {r4:.1f}v{12 - 2 * r4:.1f}'
                           f'q0 {r4:.1f} {-r4:.1f} {r4:.1f}H{left}z" fill="{color}"><title>{escape(label(r))}, '
                           f'{version}: {mid:,.4g} ({low:,.4g}–{high:,.4g})</title></path>')
            edges = [left + plot * v / (step * count) for v in (low, high)]
            d.line(edges[0], at + 6, edges[1], at + 6, INK, 1.5)
    d.save(path)


def scenario_name(r):
    return r["kind"]


def stage_name(r):
    return r["stage"].replace("_", " ") + (f" {r['size']} B" if r["size"] else "")


def table(headers, rows):
    lines = ["| " + " | ".join(headers) + " |", "| --- |" + " ---: |" * (len(headers) - 1)]
    return [*lines, *("| " + " | ".join(map(str, row)) + " |" for row in rows), ""]


def ratio_cell(r, field):
    mark = "" if r[f"separated_{field}"] else " ~"
    return f"{r[f'ratio_{field}']:.2f} [{r[f'ratio_{field}_low']:.2f}, {r[f'ratio_{field}_high']:.2f}]{mark}"


def report(path, env, runs, scenarios, stages):
    revisions = env["revisions"]
    same = revisions["before"] == revisions["after"]
    title = "Noise floor of the matched runner" if same else "Final optimization, before and after"
    lines = [f"# {title}", "",
             f"{len(runs)} validated runs of {env['window_ms']} ms on {env['cpu']}, {env['os']}. "
             f"{sum(r['completed'] for r in runs):,} commands, 0 failed.", "",
             f"Before is `{revisions['before'][:10]}`, after is `{revisions['after'][:10]}`. "
             + ("**Both are builds of the same commit, so every difference below is measurement noise.**" if same else
                "Both versions face the same load generator binary, seed and options."), "",
             "Values are medians across repetitions. Ratios divide after by before within each repetition, "
             "then show the median and [lowest, highest]. A `~` means the before and after runs overlap, "
             "so the difference is not established. Latency is per batch, so at depth 16 it covers 16 commands.", "",
             "[Environment](environment.json) · [Runs](runs.csv) · [Workers](workers.csv) · [Stage timings](stages.csv) · "
             "[Scenario comparison](scenarios.csv) · [Stage comparison](stage_comparison.csv)", "",
             "![Throughput ratio](throughput_ratio.svg)", "", "![Latency ratios](latency_ratio.svg)", "",
             "![Throughput](throughput.svg)", "", "![Stage timing ratio](stage_ratio.svg)", ""]
    groups = [(name, [r for r in scenarios if SCENARIOS[r["kind"]].group == g]) for g, name in GROUPS.items()]
    for name, rows in groups:
        if not rows:
            continue
        lines += [f"## {name}", ""]
        lines += table(["Scenario", "Before /s", "After /s", "Ratio", "Server CPU µs per command"],
                       [[r["kind"], f"{r['before_throughput']:,.0f}", f"{r['after_throughput']:,.0f}",
                         ratio_cell(r, "throughput"),
                         f"{r['before_cpu_us']:.2f} → {r['after_cpu_us']:.2f}" if "before_cpu_us" in r else "—"]
                        for r in rows])
        lines += table(["Latency µs", "p50", "p95", "p99", "p99.9", "p99.99", "Median max"],
                       [[r["kind"], *(f"{r['before_'+f]/1000:,.0f} → {r['after_'+f]/1000:,.0f}"
                                      + ("" if r["separated_"+f] else " ~") for f in LATENCIES)] for r in rows])
    by_name = {r["kind"]: r for r in scenarios}
    costs = [(label, by_name[a], by_name[b]) for label, a, b in COSTS if a in by_name and b in by_name]
    if costs:
        lines += ["## What each feature costs", "",
                  "Throughput change relative to the same workload without the feature, using medians. "
                  "`always` uses 200 keys instead of 10,000.", ""]
        lines += table(["Feature", "Before", "After"],
                       [[label, *(f"{100 * (a[v+'_throughput'] / b[v+'_throughput'] - 1):+.1f}%" for v in VERSIONS)]
                        for label, a, b in costs])
    lines += ["## Stages inside the server", "",
              "Nanoseconds per operation on one thread, without a client. Each repetition takes the median of nine samples.", ""]
    lines += table(["Stage", "Before ns", "After ns", "Ratio"],
                   [[stage_name(r), f"{r['before_median_ns']:,.0f}", f"{r['after_median_ns']:,.0f}",
                     ratio_cell(r, "median_ns")] for r in stages])
    (path / "report.md").write_text("\n".join(lines), encoding="utf-8")


def generate(path):
    env = json.loads((path / "environment.json").read_text(encoding="utf-8"))
    runs = read(path, "runs")
    validate(runs, index(read(path, "workers")), env)
    fields = ["throughput", *LATENCIES]
    if all(r.get("server_cores") for r in runs):
        # CPU covers the whole load invocation including setup, so it overstates the cost slightly.
        for r in runs:
            r["cpu_us"] = r["server_cores"] * r["cpu_seconds"] * 1e6 / r["completed"]
        fields.append("cpu_us")
    scenarios = compare(runs, ("kind",), fields)
    stages = compare(read(path, "stages"), ("stage", "size"), ["median_ns"])
    write(path / "scenarios.csv", scenarios)
    write(path / "stage_comparison.csv", stages)
    note = f"{env['repetitions']} matched repetitions · dot is the median, line spans every repetition"
    ratio_chart(path / "throughput_ratio.svg", "Throughput, after ÷ before", note + " · right is faster",
                scenarios, [("throughput", "Commands per second")], scenario_name)
    ratio_chart(path / "latency_ratio.svg", "Batch latency, after ÷ before", note + " · left is faster",
                scenarios, [("p50_ns", "p50"), ("p99_ns", "p99"), ("p999_ns", "p99.9")], scenario_name)
    value_chart(path / "throughput.svg", "Commands per second", "Bars are medians, lines span every repetition",
                scenarios, "throughput", 1000, "Thousand commands per second", scenario_name)
    ratio_chart(path / "stage_ratio.svg", "Time per operation inside the server, after ÷ before",
                note + " · left is faster", stages, [("median_ns", "Nanoseconds per operation")], stage_name)
    report(path, env, runs, scenarios, stages)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    generate(parser.parse_args().directory)
