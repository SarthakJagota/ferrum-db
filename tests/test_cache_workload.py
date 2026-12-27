"""Trace determinism and hand-checked accounting for the caching demo."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples"))
import cache_workload as demo


class ScriptedClient:
    """A two-entry FIFO cache that answers just the commands the demo sends."""

    def __init__(self, reported_rejections=0):
        self.data, self.evicted, self.reported = {}, 0, reported_rejections

    def call(self, name, key, value=None, *_):
        if name == b"GET":
            return self.data.get(key)
        if len(self.data) == 2:
            del self.data[next(iter(self.data))]
            self.evicted += 1
        self.data[key] = value
        return "+OK"

    def info(self, section):
        if section == b"MEMORY":
            return {"ferrumdb_accounted_memory_bytes": "4", "ferrumdb_peak_dataset_bytes": "4",
                    "ferrumdb_memory_rejections": str(self.reported)}
        return {"evicted_keys": str(self.evicted), "expired_keys": "0",
                "ferrumdb_eviction_index_entries": "2"}


class CacheWorkloadTests(unittest.TestCase):
    def test_traces_repeat_for_a_seed_and_have_the_requested_length(self):
        for workload in demo.WORKLOADS:
            with self.subTest(workload=workload):
                trace = demo.make_trace(workload, 50, 400, 1.0, 7)
                self.assertEqual(trace, demo.make_trace(workload, 50, 400, 1.0, 7))
                self.assertNotEqual(trace, demo.make_trace(workload, 50, 400, 1.0, 8))
                self.assertEqual(len(trace), 400)
                self.assertEqual({len(key) for key in trace}, {10})

    def test_scan_keys_are_unique_and_shift_replaces_the_working_set(self):
        scan = [k for k in demo.make_trace("scan", 50, 400, 1.0, 7) if k.startswith(b"one:")]
        self.assertEqual((len(scan), len(set(scan))), (100, 100))
        shift = demo.make_trace("shift", 50, 400, 1.0, 7)
        self.assertFalse(set(shift[:200]) & set(shift[200:]))

    def test_replay_counts_hits_misses_and_evictions(self):
        result = demo.replay(ScriptedClient(), [b"A", b"A", b"B", b"C", b"A"], b"v", 4)
        self.assertEqual((result["hits"], result["misses"], result["evicted"]), (1, 4, 2))
        self.assertEqual(result["hit_rate"], 0.2)

    def test_replay_rejects_disagreeing_server_counters(self):
        with self.assertRaises(AssertionError):
            demo.replay(ScriptedClient(reported_rejections=1), [b"A"], b"v", 4)
        with self.assertRaises(AssertionError):
            demo.replay(ScriptedClient(), [b"A"], b"v", 3)


if __name__ == "__main__":
    unittest.main()
