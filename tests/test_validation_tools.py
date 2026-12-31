"""Checks for the Phase 10B validation tools. No server or Redis needed."""
import csv
import json
import random
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "benchmarks"), str(ROOT / "tests")]

import redis_comparison as comparison  # noqa: E402
import redis_differential as differential  # noqa: E402
import reliability  # noqa: E402

RESULTS = ROOT / "benchmarks" / "results" / "redis_comparison"


class Differential(unittest.TestCase):
    def test_commands_and_replies_are_binary_safe(self):
        self.assertEqual(differential.encode(["GET", b"\0\r\n"]), b"*2\r\n$3\r\nGET\r\n$3\r\n\0\r\n\r\n")
        reply = b"*3\r\n$3\r\na\r\n\r\n$-1\r\n$0\r\n\r\n"
        self.assertEqual(reliability.array(reply), [b"a\r\n", None, b""])
        self.assertEqual(reliability.bulk(b"$2\r\n\r\n\r\n"), b"\r\n")
        self.assertIsNone(reliability.bulk(b"$-1\r\n"))
        with self.assertRaises(AssertionError):
            reliability.integer(b"-ERR no\r\n")

    def test_every_recorded_difference_really_differs(self):
        recorded = [step[1] for _, steps in differential.cases() for step in steps if isinstance(step, tuple)]
        recorded += [case[2] for case in differential.protocol_cases() if isinstance(case[2], differential.Differs)]
        self.assertEqual(len(recorded), 15)
        for item in recorded:
            self.assertNotEqual(*item.replies)
            self.assertTrue(item.reason)

    def test_random_histories_are_reproducible_and_never_repeat_a_lifetime(self):
        make = differential.random_history
        first = make(random.Random("1:0"), 300)
        self.assertEqual(first, make(random.Random("1:0"), 300))
        spans = [part for command in first if command[0] in ("EXPIRE", "SET") for part in command[2:]
                 if isinstance(part, str) and part.isdigit() and 200 <= int(part) < 9990]
        self.assertTrue(spans)
        self.assertEqual(len(spans), len(set(spans)))

    def test_only_live_lifetimes_have_a_tolerance(self):
        same = differential.same
        self.assertTrue(same(["PTTL", "k"], b":97500\r\n", b":97499\r\n"))
        self.assertFalse(same(["PTTL", "k"], b":97500\r\n", b":92499\r\n"))
        self.assertFalse(same(["TTL", "k"], b":100\r\n", b":94\r\n"))
        self.assertFalse(same(["TTL", "k"], b":1\r\n", b":-2\r\n"))
        self.assertFalse(same(["TTL", "k"], b":-1\r\n", b":-2\r\n"))
        self.assertFalse(same(["INCR", "k"], b":99\r\n", b":98\r\n"))


class Comparison(unittest.TestCase):
    def test_every_server_runs_every_case_and_the_order_rotates(self):
        runs = list(comparison.matrix(4))
        self.assertEqual(len(runs), 4 * len(comparison.CASES) * len(comparison.SERVERS))
        self.assertEqual(len(set(runs)), len(runs))
        firsts = {name for _, name, case in runs[::len(comparison.SERVERS)] if case == comparison.CASES[0]}
        self.assertEqual(firsts, set(comparison.SERVERS))

    def test_published_summary_is_derived_from_the_recorded_runs(self):
        with tempfile.TemporaryDirectory() as directory:
            for name in ("runs.csv", "environment.json"):
                shutil.copy(RESULTS / name, directory)
            comparison.summarize(Path(directory))
            derived = (Path(directory) / "summary.csv").read_text(encoding="utf-8")
        self.assertEqual(derived, (RESULTS / "summary.csv").read_text(encoding="utf-8"))
        self.assertGreaterEqual(json.loads((RESULTS / "environment.json").read_text(encoding="utf-8"))["repetitions"], 5)

    def test_an_incomplete_dataset_is_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            shutil.copy(RESULTS / "environment.json", directory)
            with (RESULTS / "runs.csv").open(encoding="utf-8", newline="") as file:
                rows = list(csv.reader(file))
            with (Path(directory) / "runs.csv").open("w", encoding="utf-8", newline="") as file:
                csv.writer(file).writerows(rows[:-1])
            with self.assertRaises(ValueError):
                comparison.summarize(Path(directory))


class Reliability(unittest.TestCase):
    def test_journal_frame_boundaries(self):
        frame = (9).to_bytes(4, "little") + bytes(9) + bytes(4)
        self.assertEqual(reliability.frame_ends(bytes(12) + frame * 2), [12, 29, 46])

    def test_checks_cover_the_release_list(self):
        self.assertEqual(set(reliability.CHECKS), {
            "increments", "conditional", "large", "malformed", "churn", "expiration", "eviction", "recovery",
            "corruption", "shutdown", "signals", "demos", "mixed"})


if __name__ == "__main__":
    unittest.main()
