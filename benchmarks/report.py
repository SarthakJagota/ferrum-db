"""Build a self-contained, offline HTML view of the measured storage CSV."""

import argparse
import csv
from html import escape
from math import log10
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
PAGE = """<!doctype html>
<html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>FerrumDB | Storage measurements</title>
<style>
* {box-sizing:border-box}
body {margin:auto;background:#f4f6f8;color:#122b3c;font:15px/1.5 system-ui,sans-serif;
      max-width:1300px;padding:2% 3% 5%}
h1,h2 {letter-spacing:-.03em;margin:.5rem 0} h2 {font-size:1.2rem}
header {border-top:4px solid #cf4e20;padding:1rem 0 1.5rem}
small {color:#536a78} section,.scroll {background:white;border:1px solid #d9e1e5;
        border-radius:8px;padding:1rem;min-width:0}
.grid {display:grid;gap:1rem;grid-template-columns:repeat(auto-fit,minmax(min(100%,455px),1fr))}
.line {display:grid;grid-template-columns:8em 1fr 6em;align-items:center;gap:.5rem;margin:.45rem 0;
       font-size:14px;font-variant-numeric:tabular-nums}
.track {background:#eef2f5;height:.7rem;border-radius:2px}
.bar {background:#126d74;height:100%;border-radius:2px}
.alt {background:#d65d29} .line b {text-align:right}
.scroll {overflow:auto;padding:0;max-height:68vh}
table {border-collapse:collapse;width:100%;font-size:14px;font-variant-numeric:tabular-nums}
td,th {text-align:right;white-space:nowrap;padding:.55rem .8rem;border-bottom:1px solid #edf0f3}
td:first-child,th:first-child {text-align:left}
th {position:sticky;top:0;background:#18384b;color:white}
tr:hover {background:#f0f9f8}
input {padding:.6rem;border:1px solid #98aeb8;border-radius:4px;font:inherit;max-width:100%}
label {display:inline-block;margin:1rem 0} output {padding:.6rem}
</style><body>
<header><strong>FERRUMDB &nbsp; / &nbsp; PHASE 4D</strong>
<h1>Storage measurements</h1>
Single-threaded, in-process · Criterion mean of 40 samples · 95% bootstrap confidence intervals
<br><small>One host and one run. See docs/benchmarks.md for setup and timing boundaries.
Intervals describe the mean. Rates use the complete batch or trace.</small></header>
<div class="grid">
"""
TABLE = """</div>
<h2 style="margin-top:2rem">All measurements</h2>
<small>Time per call, complete batch or trace. A multi-key item is one input key occurrence.
A mixed item is one operation. Controls count iterations.</small><br>
<label>Filter <input type="search" id="filter" placeholder="e.g. mget present"></label>
<output id="count" aria-live="polite"></output>
<div class="scroll"><table><thead><tr><th>Criterion ID</th><th>Entries</th><th>Batch</th>
<th>Mean (ns)</th><th>95% CI (ns)</th><th>ns / item</th><th>Items / s</th>
</tr></thead><tbody>"""
END = r"""</tbody></table></div>
<script>
const search = document.querySelector('#filter'), rows = document.querySelectorAll('tbody tr');
function filter() {
  const terms = search.value.toLowerCase().trim().split(/\s+/);
  let shown = 0;
  for (const row of rows) {
    const id = row.cells[0].textContent.toLowerCase();
    row.hidden = !terms.every(t => id.includes(t));
    if (!row.hidden) shown++;
  }
  document.querySelector('#count').textContent = shown + ' of ' + rows.length;
}
search.addEventListener('input', filter);
filter();
</script></body></html>"""


def chart(title, note, points, log=False):
    scale = log10 if log else float
    peak = max(scale(v) for _, v, _ in points)
    yield f"<section><h2>{title}</h2><small>{note}</small>"
    for label, v, other in points:
        width = 100 * scale(v) / peak
        color = "alt" if other else ""
        yield (f'<div class="line"><span>{label}</span><div class="track">'
               f'<div class="bar {color}" style="width:{width:.4f}%"></div></div>'
               f'<b>{v:,.2f}</b></div>')
    yield "</section>"


def render(rows):
    yield PAGE
    index = {(r["group"], r["operation"], r["parameter"]): r for r in rows}

    def metric(group, op, param, field="mean_ns"):
        return float(index[group, op, str(param)][field])

    sizes = [(1_000, "1k"), (10_000, "10k"), (100_000, "100k"), (1_000_000, "1M")]
    yield from chart("GET hits by dataset", "Mean ns per borrowed lookup", [
        (f"{label} {mode}", metric("B_scale", f"get_hit_{mode}", n), mode == "shuffled")
        for n, label in sizes for mode in ("hot", "shuffled")])
    yield from chart("GET with a payload copy", "Mean ns including allocation and drop · log₁₀ axis from 1 ns", [
        (label, metric("C_payload", "get_copy", n), False)
        for n, label in [(16, "16 B"), (128, "128 B"), (1024, "1 KiB"),
                         (16384, "16 KiB"), (1048576, "1 MiB")]], log=True)
    yield from chart("MGET by batch size", "Million keys/s · all keys present", [
        (f"Batch {n}", metric("D_multi", "mget_present", n, "items_per_second") / 1e6, False)
        for n in (1, 10, 100, 1000)])
    yield from chart("APPEND to 64 bytes", "Mean ns · suffix size and initial capacity condition", [
        (f"{label} {op}", metric("F_append", op, n), op == "grow")
        for n, label in [(16, "16 B"), (16384, "16 KiB")] for op in ("spare", "grow")])
    yield from chart("Statistics by dataset", "Mean ns per detached snapshot", [
        (label, metric("G_accounting", "stats", n), False) for n, label in sizes])
    yield from chart("Mixed workloads", "Million operations/s · 10,000 operations per trace", [
        (f"{p}% reads", metric("I_mixed", "read_pct", p, "items_per_second") / 1e6, False)
        for p in (95, 50, 20)])
    yield TABLE
    for r in rows:
        name = "/".join(filter(None, (r["group"], r["operation"], r["parameter"])))
        fields = [name, r["entries"] or "—", r["batch_size"], f'{float(r["mean_ns"]):,.3f}',
                  f'{float(r["ci95_low_ns"]):,.3f} – {float(r["ci95_high_ns"]):,.3f}',
                  f'{float(r["ns_per_item"]):,.3f}', f'{float(r["items_per_second"]):,.0f}']
        yield "<tr>" + "".join(f"<td>{escape(field)}</td>" for field in fields) + "</tr>"
    yield END


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("csv", nargs="?", type=Path,
                        default=ROOT / "benchmarks/results/storage_baseline.csv")
    args = parser.parse_args()
    with args.csv.open(encoding="utf-8") as f:
        rows = list(csv.DictReader(f))
    output = ROOT / "target/storage-report.html"
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text("\n".join(render(rows)), encoding="utf-8")
    print(f"Wrote {output.name} with {len(rows)} measurements")


if __name__ == "__main__":
    main()
