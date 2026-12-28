"""Small deterministic fixtures for the matched version comparison."""
import json
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "benchmarks"))
import engine_runner as engines
import final_report as report
import final_runner as runner
import tail_runner as tail


def fixture(case, run, batches):
    data = defaultdict(list)
    data["RUN"] = [(case.window_ms * 1_000_000, case.clients * batches, 0, 0)]
    data["WORKER"] = [(i, i + 1, batches, 0, 20, 30, 50, 80, 10) for i in range(case.clients)]
    data["LATENCY"] = [[1, 20, 3, 18, 19, 20, 30, 40, 50, 50, [0] * 9]]
    cpu = dict(cpu_seconds=2, server_cores=1.5, client_cores=1)
    row, workers = engines.summarize(run, case, data, cpu, defaultdict(list))
    return runner.closed_loop(row), workers


def experiment(path, after_batches=20, reps=2):
    names = ["get", "set d16"]
    env = dict(scenarios=names, repetitions=reps, window_ms=1000, cpu="test", os="test",
               revisions=dict(before="a" * 40, after="WORKTREE"), sha256=dict(before="1", after="2"))
    (path / "environment.json").write_text(json.dumps(env))
    for run, case in enumerate(runner.matrix(names, reps, 1000), 1):
        row, workers = fixture(case, run, after_batches if case.version == "after" else 10)
        tail.append(path, "runs", [row])
        tail.append(path, "workers", workers)
    for rep in range(1, reps + 1):
        for version, time in zip(runner.VERSIONS, (100.0, 25.0)):
            tail.append(path, "stages", [dict(rep=rep, version=version, stage="crc32", size=64,
                                              median_ns=time, low_ns=time, high_ns=time)])
    return env


class FinalOptimizationChecks(unittest.TestCase):
    def test_versions_are_matched_and_take_turns_going_first(self):
        cases = list(runner.matrix(list(runner.SCENARIOS), 4, 1000))
        self.assertEqual(len(cases), len(runner.SCENARIOS) * 4 * 2)
        first = defaultdict(list)
        for a, b in zip(cases[::2], cases[1::2]):
            self.assertEqual(a._replace(version=b.version), b)
            self.assertEqual({a.version, b.version}, set(runner.VERSIONS))
            first[a.kind].append(a.version)
        for order in first.values():
            self.assertEqual(order.count("before"), 2)
            self.assertNotEqual(order[0], order[1])
        for scenario in runner.SCENARIOS.values():
            self.assertIn(scenario.group, report.GROUPS)
        for _, scenario, base in report.COSTS:
            self.assertIn(scenario, runner.SCENARIOS)
            self.assertIn(base, runner.SCENARIOS)

    def test_stage_output_survives_test_runner_prefixes(self):
        output = "test a ... HOT crc32,64,2.5,1.0,3.0\nHOT crc32,128,4.0,4.0,4.0\nok\n"
        self.assertEqual([(r["stage"], r["size"], r["median_ns"]) for r in runner.parse_hot(output)],
                         [("crc32", 64, 2.5), ("crc32", 128, 4)])
        for bad in ("", "HOT a,1,1.0,2.0,3.0", "HOT a,1,1.0,1.0,1.0\n" * 2):
            with self.assertRaises(ValueError):
                runner.parse_hot(bad)

    def test_ratios_pair_repetitions_and_flag_overlap(self):
        rows = [dict(kind="x", rep=rep, version=version, v=value) for version, values in
                (("before", (10, 20)), ("after", (20, 60))) for rep, value in enumerate(values)]
        item, = report.compare(rows, ("kind",), ["v"])
        self.assertEqual((item["ratio_v"], item["ratio_v_low"], item["ratio_v_high"]), (2.5, 2, 3))
        self.assertEqual(item["separated_v"], 0)
        rows[2]["v"] = 21
        self.assertEqual(report.compare(rows, ("kind",), ["v"])[0]["separated_v"], 1)
        for broken in (rows[:-1], [*rows, rows[0]]):
            with self.assertRaises(ValueError):
                report.compare(broken, ("kind",), ["v"])

    def test_report_regenerates_identically_and_leaves_raw_data_alone(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            experiment(path)
            raw = {p.name: p.read_bytes() for p in path.iterdir()}
            report.generate(path)
            first = {p.name: p.read_bytes() for p in path.iterdir()}
            report.generate(path)
            self.assertEqual(first, {p.name: p.read_bytes() for p in path.iterdir()})
            self.assertEqual(raw, {name: first[name] for name in raw})
            text = first["report.md"].decode()
            self.assertIn("2.00 [2.00, 2.00]", text)
            self.assertIn("0.25 [0.25, 0.25]", text)
            charts = [name for name in first if name.endswith(".svg")]
            self.assertEqual(len(charts), 4)
            for name in charts:
                ET.fromstring(first[name])
                self.assertIn(f"]({name})", text)

    def test_incomplete_or_altered_runs_are_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            env = experiment(path)
            runs, workers = report.read(path, "runs"), report.index(report.read(path, "workers"))
            report.validate(runs, workers, env)
            with self.assertRaises(ValueError):
                report.validate(runs[:-1], workers, env)
            for field, value in (("throughput", 1), ("failed", 1), ("version", "other"), ("p50_ns", 99)):
                changed = [dict(runs[0], **{field: value}), *runs[1:]]
                with self.assertRaises(ValueError):
                    report.validate(changed, workers, env)

    def test_a_starved_worker_keeps_every_column(self):
        case = next(runner.matrix(["get"], 1, 1000))
        full, _ = fixture(case, 1, 10)
        with tempfile.TemporaryDirectory() as temp:
            starved = dict(full, run=2, ratio=None)
            for row in (full, starved):
                tail.append(Path(temp), "runs", [row])
            lines = (Path(temp) / "runs.csv").read_text().splitlines()
            self.assertEqual({line.count(",") for line in lines}, {lines[0].count(",")})
            self.assertIsNone(report.read(Path(temp), "runs")[1]["ratio"])

    def test_axis_steps_enclose_the_data(self):
        self.assertEqual(report.ticks(.9, 1.1), [.5, 1, 2])
        self.assertEqual(report.ticks(.2, 5), [.2, .5, 1, 2, 5])


if __name__ == "__main__":
    unittest.main()
