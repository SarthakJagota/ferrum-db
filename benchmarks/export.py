"""Summarize a complete Phase 4D run. Uses only the Python standard library."""

import argparse
import csv
import json
import math
from collections import Counter
from pathlib import Path
from statistics import fmean

ROOT = Path(__file__).resolve().parents[1]
TARGET = ROOT / "target"
COUNTS = dict(A_basic=14, B_scale=28, C_payload=25, D_multi=40, E_integer=24,
              F_append=6, G_accounting=4, H_hashmap=5, I_mixed=3, control=4)


def dimensions(group, op, param):
    # Describe the initial fixture. Inserts and deletions change membership
    # temporarily. One Criterion iteration is a whole batch or trace in D/I.
    entries, size, batch, access = 10_000, 64, 1, "shuffled"
    incoming = ""
    if group == "control":
        entries, size, access = "", "", "control"
    elif group == "B_scale":
        entries = int(param)
        access = op.split("_")[-1]
    elif group == "C_payload":
        size = int(param)
        entries = min(1024, (16 * 1024 * 1024) // size)
        if op == "append_grow":
            incoming = size
    elif group == "D_multi":
        batch = int(param)
        access = next(p for p in ("present", "half_missing", "duplicates") if op.endswith(p))
    elif group == "E_integer":
        entries, access = 128, "reset_shuffled"
        subtract = op.startswith("decr")
        size = dict(small=2, large=18, missing=0, width=3 if subtract else 2,
                    invalid=2, overflow=20 if subtract else 19)[param]
    elif group == "F_append":
        entries, incoming = 128, int(param)
        if op == "missing":
            size = 0
    elif group == "G_accounting":
        entries, access = int(param), "snapshot"
    elif group == "I_mixed":
        access, batch, op = f"shuffled_{param}pct_reads", entries, "mixed"
    if op.startswith(("insert", "overwrite", "nx_", "xx_", "mset", "mixed")):
        incoming = {"overwrite_smaller": 16, "overwrite_larger": 256}.get(op, size)
    return dict(entries=entries, key_bytes=16 if entries else "", value_bytes=size,
                input_bytes=incoming, batch_size=batch, access=access)


def read_case(directory, datasets):
    def load(name):
        return json.loads((directory / f"{name}.json").read_text(encoding="utf-8"))

    meta = load("benchmark")
    sample = load("sample")
    estimate = load("estimates")["mean"]
    interval = estimate["confidence_interval"]
    name = meta["full_id"]
    group, op, param = meta["group_id"], meta["function_id"], meta["value_str"]
    dims = dimensions(group, op, param)
    batch = dims["batch_size"]
    copied = dims["value_bytes"] if op == "get_copy" else 0
    expected = {"Bytes": copied} if copied else {"Elements": batch}
    if meta["throughput"] != expected:
        raise ValueError(f"{name}: unexpected throughput definition")

    iters, times = sample["iters"], sample["times"]
    ns = estimate["point_estimate"]
    if (len(iters) != 40 or len(times) != 40 or sample["sampling_mode"] != "Flat"
            or interval["confidence_level"] != 0.95 or min(iters) <= 0 or min(times) <= 0
            or not math.isclose(fmean(t / n for t, n in zip(times, iters)), ns)):
        raise ValueError(f"{name}: expected full-profile samples and matching mean")

    dataset = datasets[dims["entries"]] if group in ("B_scale", "G_accounting") else {}
    unit = {"D_multi": "keys", "I_mixed": "operations", "control": "iterations"}.get(
        group, "operations"
    )
    return dict(group=group, operation=op, parameter=param, **dims,
                logical_bytes=dataset.get("logical_bytes", ""),
                buffer_bytes=dataset.get("buffer_bytes", ""),
                map_capacity=dataset.get("map_capacity", ""),
                mean_ns=round(ns, 6), ci95_low_ns=round(interval["lower_bound"], 6),
                ci95_high_ns=round(interval["upper_bound"], 6),
                ns_per_item=round(ns / batch, 6), item_unit=unit,
                items_per_second=round(batch * 1e9 / ns, 3),
                bytes_per_second=round(copied * 1e9 / ns, 3) if copied else "",
                samples=len(times), total_iterations=int(sum(iters)),
                timed_ms=round(sum(times) / 1e6, 4), warmup_ms=500, target_ms=2000,
                bootstrap_resamples=20000)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=TARGET / "storage_baseline.csv")
    args = parser.parse_args()
    with (TARGET / "storage-datasets.csv").open(encoding="utf-8") as f:
        datasets = {int(row["entries"]): row for row in csv.DictReader(f)}
    files = (TARGET / "criterion").glob("**/phase4d/benchmark.json")
    rows = [read_case(path.parent, datasets) for path in sorted(files)]
    counts = Counter(row["group"] for row in rows)
    ids = {(row["group"], row["operation"], row["parameter"]) for row in rows}
    if counts != COUNTS or len(ids) != len(rows):
        raise SystemExit(f"Incomplete or duplicate Phase 4D matrix: {counts}")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with args.output.open("w", newline="", encoding="utf-8") as f:
        writer = csv.DictWriter(f, fieldnames=rows[0].keys(), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)
    print(f"Exported {len(rows)} verified measurements to {args.output.name}")


if __name__ == "__main__":
    main()
