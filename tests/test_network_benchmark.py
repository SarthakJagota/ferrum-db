"""Network tooling checks. Build the release server before running this file."""
import csv
import io
import json
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import network_report as report
import network_runner as runner


class NetworkTools(unittest.TestCase):
    def test_cleanup_on_exception_and_on_success(self):
        binary = runner.TARGET / "release" / ("ferrumdb" + runner.EXE)
        with tempfile.TemporaryFile() as log:
            with self.assertRaisesRegex(RuntimeError, "injected"):
                with runner.server(binary, 0, log) as (port, failed):
                    self.assertGreater(port, 0)
                    raise RuntimeError("injected")
            self.assertIsNotNone(failed.poll())
            with runner.server(binary, 0, log) as (_, healthy):
                self.assertIsNone(healthy.poll())
            self.assertIsNotNone(healthy.poll())

    def test_per_worker_histograms_merge_without_control_connection(self):
        short = [2] + [0]*31
        long = [0, 0, 2] + [0]*29
        rows = [[8, 2, 2, 1, 8, 4, short, long],
                [9, 2, 8, 4, 2, 1, long, short],
                [10, 1, 100, 100, 200, 200, [], []]]
        messages = ["LOCK " + json.dumps(row) for row in rows]
        result = runner.locks(messages, [8, 9], 2)
        self.assertEqual(result["acquisitions"], 4)
        self.assertEqual(result["wait_total_ns"], 10)
        self.assertEqual(result["hold_mean_ns"], 2.5)
        self.assertEqual(result["wait_p50_upper_ns"], 1)
        self.assertEqual(result["hold_p99_upper_ns"], 4)
        with self.assertRaises(ValueError):
            runner.locks(messages, [8, 9, 11], 2)
        with self.assertRaises(ValueError):
            runner.locks(messages, [8], 1)

    def test_raw_columns_match_across_server_builds(self):
        output = io.StringIO()
        runner.write_row(output, dict(workload="get", traced=0))
        runner.write_row(output, dict(workload="get", traced=1, acquisitions=3))
        rows = list(csv.DictReader(io.StringIO(output.getvalue())))
        self.assertEqual([r["acquisitions"] for r in rows], ["", "3"])
        self.assertNotIn(None, rows[1])

    def test_summary_rejects_missing_and_invalid_measurements(self):
        env = dict(mode="smoke", repetitions=1, seed=7)
        with self.assertRaises(ValueError):
            report.summarize([], env)
        row = dict(workload="get", clients=4, value_bytes=64, depth=4, traced=0,
                   operations=10, failed=1)
        with self.assertRaises(ValueError):
            report.summarize([row], env)

    def test_matrix_has_distinct_scenarios(self):
        cases = list(runner.scenarios("full"))
        self.assertEqual(len(cases), len({spec for spec, _ in cases}))
        self.assertEqual(len(cases), 103)
        self.assertEqual(sum(traced for _, traced in cases), 14)

    def test_svg_uses_only_supplied_points_and_includes_range(self):
        with tempfile.TemporaryDirectory(dir=runner.TARGET) as temp:
            path = Path(temp) / "chart.svg"
            values = [dict(rate=12, rate_low=8, rate_high=16)]
            report.chart(path, "Test & sample", "1 run", "Clients", "Commands/s",
                         "rate", 1, [1], {"get": values})
            doc = ET.parse(path)
            self.assertEqual(len(doc.findall(".//{*}circle")), 1)
            self.assertIn("Whiskers", path.read_text(encoding="utf-8"))


if __name__ == "__main__":
    unittest.main()
