"""Turn validated network_runner output into tables and dependency-free SVGs."""
import argparse
import csv
import json
import math
from collections import defaultdict
from html import escape
from pathlib import Path
from statistics import median

from network_runner import scenarios

FIELDS = ("commands_s", "mean_ns", "p50_ns", "p95_ns", "p99_ns", "key_ops_s", "mib_s",
          "max_ns", "wait_mean_ns", "hold_mean_ns", "wait_p95_upper_ns", "hold_p95_upper_ns",
          "wait_p99_upper_ns", "hold_p99_upper_ns", "wait_max_ns", "hold_max_ns")
COLORS = ("#0066bd", "#bd4904", "#00795c", "#823c99")
LABEL = {"shared": "Shared INCR", "independent": "Independent INCR",
         "read-heavy": "90% GET", "balanced": "50% GET", "write-heavy": "10% GET"}


def group(row):
    return row["workload"], int(row["clients"]), int(row["value_bytes"]), int(row["depth"]), int(row["traced"])


def summarize(rows, env):
    groups = defaultdict(list)
    for row in rows:
        key = group(row)
        n = int(row["clients"]) * int(row["operations"])
        if (int(row["failed"]) or int(row["unfinished"]) or int(row["successful"]) != n
                or int(row["completed"]) != n or int(row["seed"]) != env["seed"]
                or int(row["batches"]) != key[1] * math.ceil(int(row["operations"])/key[3])
                or not math.isclose(float(row["commands_s"]), n*1e9/int(row["elapsed_ns"]), abs_tol=.001)
                or (key[-1] and int(row["acquisitions"]) != n)):
            raise ValueError(f"invalid measurement {key}")
        groups[key].append(row)
    expected = set()
    for (work, clients, size, depth), compare in scenarios(env["mode"]):
        for traced in range(1 + compare):
            expected.add((work, clients, 0 if work in ("ping", "shared", "independent") else size, depth, traced))
    if set(groups) != expected:
        raise ValueError(f"incomplete or unexpected scenarios {set(groups) ^ expected}")
    output = {}
    for key, runs in groups.items():
        if sorted(int(row["rep"]) for row in runs) != list(range(1, env["repetitions"] + 1)):
            raise ValueError(f"missing or duplicate repetitions {key}")
        first = runs[0]
        record = {k: first[k] for k in ("workload", "clients", "value_bytes", "depth", "traced",
                                        "keys", "operations", "width", "warmup", "completed", "reads", "writes")}
        if any(row[k] != v for row in runs for k, v in record.items()):
            raise ValueError(f"inconsistent configurations {key}")
        record["runs"] = len(runs)
        for field in FIELDS:
            if not first[field]:
                continue
            values = [float(r[field]) for r in runs]
            record[field] = median(values)
            record[field+"_low"] = min(values)
            record[field+"_high"] = max(values)
        output[key] = record
    return output


def chart(path, title, subtitle, horizontal, vertical, field, scale, xs, series):
    """Draw observed medians with min/max whiskers. No interpolation between points."""
    values = [d[field+"_high"]/scale for data in series.values() for d in data]
    step = max(values)/5
    base = 10 ** math.floor(math.log10(step)) if step else 1
    step = math.ceil(step/base)*base
    top = 5*step or 1
    svg = ['<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 960 530" role="img">',
           f'<title>{escape(title)}</title>', '<rect width="960" height="530" fill="#fff"/>',
           '<g font-family="Segoe UI, sans-serif" fill="#152d42">']

    def text(x, y, label, size=14, anchor="start", extra=""):
        svg.append(f'<text x="{x}" y="{y}" font-size="{size}" text-anchor="{anchor}" {extra}>'
                   f'{escape(str(label))}</text>')

    def line(x, y, x2, y2, color, weight=1):
        svg.append(f'<path d="M{x:.1f} {y:.1f} L{x2:.1f} {y2:.1f}" stroke="{color}" stroke-width="{weight}"/>')

    text(32, 37, title, 24, extra='font-weight="bold"')
    text(32, 65, subtitle, 15)
    text(108, 132, vertical, 14, extra='font-weight="bold"')
    for i in range(6):
        y = 438 - i*58
        line(108, y, 920, y, "#dbe4ed")
        tick = f"{step*i:,.0f}" if step >= 1 else f"{step*i:.3g}"
        text(96, y+5, tick, anchor="end")
    for i, label in enumerate(xs):
        text(108+(i+.5)*812/len(xs), 464, label, anchor="middle")
    text(514, 491, horizontal, 15, "middle", 'font-weight="bold"')
    text(514, 518, "Dots show run medians. Whiskers span the lowest and highest run.", 13, "middle")
    for j, (label, data) in enumerate(series.items()):
        color = COLORS[j]
        x = 110+j*200
        line(x, 96, x+20, 96, color, 5)
        text(x+28, 101, LABEL.get(label, label.upper()), 15)
        for i, record in enumerate(data):
            x = 108+(i+.5)*812/len(xs)+(j-(len(series)-1)/2)*15
            y, low, high = [438-record[field+suffix]/scale/top*290 for suffix in ("", "_low", "_high")]
            line(x, low, x, high, color, 2)
            for yy in (low, high):
                line(x-5, yy, x+5, yy, color, 2)
            svg.append(f'<circle cx="{x:.1f}" cy="{y:.1f}" r="4.6" fill="{color}"><title>'
                       f'{label} · {xs[i]} · {record[field]/scale:,.3f}</title></circle>')
    svg.append("</g></svg>")
    path.write_text("\n".join(svg)+"\n", encoding="utf-8")


def render(directory, data, env):
    clients = sorted({k[1] for k in data})
    config = f'Loopback · depth 1 · {env["repetitions"]} runs · 10,000 keys × 64 B for GET and SET'
    links = []

    def plot(name, title, works, field="commands_s", unit="Commands/s", scale=1,
             xs=clients, axis="Concurrent clients", note=config, traced=0):
        series = {}
        for work in works:
            series[work] = []
            for x in xs:
                size = 0 if work in ("ping", "shared", "independent") else 64
                key = (work, x, size, 1, traced)
                if name == "payload":
                    key = (work, 8, x, 1, 0)
                elif name == "pipeline":
                    key = (work, 8, size, x, 0)
                series[work].append(data[key])
        chart(directory / (name+".svg"), title, note, axis, unit, field, scale, xs, series)
        links.append(f"![{title}]({name}.svg)")

    base = ("ping", "get", "set")
    plot("scaling", "Throughput by client count", base)
    for p in (95, 99):
        plot(f"p{p}", f"p{p} command latency by client count", base, f"p{p}_ns", "Microseconds", 1000)
    plot("mix", "Read and write mixes", ("read-heavy", "balanced", "write-heavy"))
    plot("counters", "Shared and independent counters", ("shared", "independent"),
         note="Loopback · depth 1 · one shared key or one per connection · initial value 0")
    plot("payload", "Throughput by value size", ("get", "set"), xs=[16,64,256,1024,4096,16384,65536],
         axis="Value bytes (discrete sizes)", note="8 clients · depth 1 · up to 10,000 keys and 8 MiB of values · loopback")
    plot("pipeline", "Throughput by pipeline depth", ("get", "set", "shared"), xs=[1,4,16,64],
         axis="Commands per batch", note="8 clients · 10,000 keys × 64 B for GET and SET · one INCR key · loopback")
    for metric in ("wait", "hold"):
        plot(metric, f"Mean command mutex {metric} by client count", ("get", "shared"),
             metric+"_mean_ns", "Nanoseconds per acquisition", traced=1,
             note="Instrumented · depth 1 · GET on 10,000 keys × 64 B or INCR on one key · loopback")
    return links


def tables(directory, data, links):
    lines = ["# FerrumDB network measurements", "",
             "Each row reports medians across runs. Brackets give the observed throughput range. "
             "Latency is in microseconds per complete batch. Depth one measures a single command. "
             "All measurements passed validation. The [raw results](raw.csv) include each run's extrema and counts.",
             "", *[s+"\n" for s in links], "## Default server", "",
             "| Workload | Clients | Bytes | Keys | Depth | Commands/run | Commands/s [low, high] | Mean µs | p50 µs | p95 µs | p99 µs | MiB/s | Key ops/s |",
             "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for (work, clients, size, depth, traced), r in data.items():
        if traced:
            continue
        latency = " | ".join(f"{r[p+'_ns']/1000:,.2f}" for p in ("mean","p50","p95","p99"))
        lines.append(f"| {work} | {clients} | {size} | {r['keys']} | {depth} | {r['completed']} | "
                     f"{r['commands_s']:,.0f} [{r['commands_s_low']:,.0f}, {r['commands_s_high']:,.0f}] | "
                     f"{latency} | {r['mib_s']:.2f} | {r['key_ops_s']:,.0f} |")
    if not any(k[-1] for k in data):
        (directory / "report.md").write_text("\n".join(lines)+"\n", encoding="utf-8")
        return
    lines.extend(["", "## Command mutex", "",
                  "Rate change compares traced and plain medians. Negative means lower throughput with tracing. "
                  "Wait and hold are medians of run means. The p95 columns use histogram upper bounds.", "",
                  "| Workload | Clients | Plain/s | Traced/s | Change | Mean wait ns | Mean hold ns | p95 wait ≤ ns | p95 hold ≤ ns |",
                  "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"])
    for (work, n, size, depth, traced), r in data.items():
        if traced:
            base = data[work, n, size, depth, 0]["commands_s"]
            rate = r["commands_s"]
            lines.append(f"| {work} | {n} | {base:,.0f} | {rate:,.0f} | {100*(rate/base-1):+.1f}% | "
                         f"{r['wait_mean_ns']:.1f} | {r['hold_mean_ns']:.1f} | "
                         f"{r['wait_p95_upper_ns']:.0f} | {r['hold_p95_upper_ns']:.0f} |")
    lines.extend(["", "## Rare delays", "",
                  "The p99 bounds are medians across traced runs. Each maximum is the largest "
                  "single observation across all repetitions. The plain client and traced server "
                  "columns come from different runs and cannot be matched request by request.", "",
                  "| Workload | Clients | Plain batch max ms | Wait p99 ≤ µs | Hold p99 ≤ µs | Wait max ms | Hold max ms |",
                  "| --- | ---: | ---: | ---: | ---: | ---: | ---: |"])
    for (work, n, size, depth, traced), r in data.items():
        if traced:
            plain_max = data[work, n, size, depth, 0]["max_ns_high"]
            lines.append(f"| {work} | {n} | {plain_max/1e6:.3f} | "
                         f"{r['wait_p99_upper_ns']/1000:.3f} | {r['hold_p99_upper_ns']/1000:.3f} | "
                         f"{r['wait_max_ns_high']/1e6:.3f} | {r['hold_max_ns_high']/1e6:.3f} |")
    (directory / "report.md").write_text("\n".join(lines)+"\n", encoding="utf-8")


def generate(directory):
    env = json.loads((directory / "environment.json").read_text(encoding="utf-8"))
    with (directory / "raw.csv").open(newline="") as file:
        data = summarize(csv.DictReader(file), env)
    fields = list(dict.fromkeys(k for row in data.values() for k in row))
    with (directory / "summary.csv").open("w", newline="") as file:
        writer = csv.DictWriter(file, fieldnames=fields, lineterminator="\n")
        writer.writeheader()
        writer.writerows(data.values())
    links = render(directory, data, env) if env["mode"] == "full" else []
    tables(directory, data, links)
    print(f"Validated {len(data)} configurations and generated {len(links)} charts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    generate(parser.parse_args().directory)
