"""Small deterministic fixtures for the paired comparison and reporting code."""
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import engine_report as report
import engine_runner as runner


def fixture(case, run):
    data = defaultdict(list)
    n = case.clients
    data["RUN"] = [(case.window_ms*1_000_000, n*10, 0, 0)]
    data["WORKER"] = [(i, i+1, 10, 0, 20, 30, 50, 80, 10) for i in range(n)]
    for label in ("LATENCY", "DISPATCH", "ARRIVAL"):
        data[label] = [[1, 20, 3, 18, 19, 20, 30, 40, 50, 50, [0]*9]]
    log = defaultdict(list)
    if case.kind == "queue":
        log["QUEUE"] = [(i+1, 10, 1, [10]*5, [5]*5) for i in range(n)]
        log["QUEUE"].append((999, 1000, 300, [1000]*5, [500]*5))
    return runner.summarize(run, case, data, {"client_cores": None, "server_cores": None}, log)


class ComparisonChecks(unittest.TestCase):
    def test_matched_matrix_and_alternating_order(self):
        cases = list(runner.matrix(False))
        primary = [c for c in cases if c.kind == "primary"]
        self.assertEqual(len(primary), 6*5*3*2)
        paired = [c for c in cases if c.kind != "queue"]
        first = defaultdict(list)
        for a, b in zip(paired[::2], paired[1::2]):
            self.assertEqual(a[:-2], b[:-2])
            self.assertEqual({a.engine, b.engine}, {"mutex", "dedicated"})
            first[a[1:-2]].append(a.engine)
        for values in first.values():
            self.assertEqual(len(values), 3)
            self.assertNotEqual(values[0], values[1])
            self.assertEqual(values[0], values[2])
        for work in ("get", "shared"):
            for n in (32, 64):
                caps = [c.capacity for c in cases if c.kind == "queue"
                        and c.workload == work and c.clients == n]
                self.assertCountEqual(caps, runner.CAPACITIES*3)

    def test_relative_changes_and_undefined_baselines(self):
        self.assertEqual(report.change(80, 100), 25)
        self.assertEqual(report.change(100, 80, True), 20)
        self.assertEqual(report.change(80, 100, True), -25)
        self.assertEqual(report.change(2, 0), -100)
        self.assertIsNone(report.change(0, 20))
        self.assertIsNone(report.change(None, 1))
        self.assertIsNone(report.change(10, None))

    def test_pipeline_counts_commands_but_samples_batches(self):
        c = runner.Case(1, "pipeline", "get", 8, 16, 0, 3000, "dedicated", 1024)
        r, workers = fixture(c, 1)
        self.assertEqual((r["completed"], r["batches"]), (1280, 80))
        self.assertEqual(workers[0]["completed"], 160)
        self.assertEqual(r["p99_ns"], 30)
        self.assertAlmostEqual(r["throughput"], 1280/3)

    def test_control_traffic_is_excluded_from_queue_times(self):
        c = runner.Case(1, "queue", "shared", 64, 1, 0, 3000, "dedicated", 1)
        r, _ = fixture(c, 1)
        self.assertEqual(r["saturated"], 64)
        self.assertEqual(r["submission_ns"], 1)
        self.assertEqual(r["residence_max_ns"], 5)

    def test_missed_slots_are_explicit(self):
        c = runner.Case(1, "arrival", "get", 8, 1, 25000, 3000, "mutex", 0)
        r, _ = fixture(c, 1)
        self.assertEqual((r["offered"], r["completed"], r["missed"]), (75000, 80, 74920))
        self.assertEqual(r["arrival_p99_ns"], 30)
        self.assertEqual(r["failed"], 0)

    def test_invalid_runs_rejected_and_missing_cpu_omitted(self):
        rows, workers = [], {}
        for i, c in enumerate(runner.matrix(True), 1):
            r, workers[i] = fixture(c, i)
            rows.append(r)
        report.validate(rows, workers, True)
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            report.plots(path, rows)
            self.assertFalse((path/"server_cores.svg").exists())
            for chart in path.glob("*.svg"):
                ET.parse(chart)
        with self.assertRaises(ValueError):
            report.validate(rows[:-1], workers, True)
        workers[1][0]["completed"] += 1
        with self.assertRaises(ValueError):
            report.validate(rows, workers, True)


if __name__ == "__main__":
    unittest.main()
