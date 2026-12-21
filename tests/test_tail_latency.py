"""Deterministic fixtures only. No live load or hardware thresholds."""
import io
import struct
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "benchmarks"))
import tail_report as report
import tail_runner as runner


class TailChecks(unittest.TestCase):
    def test_empty_and_zero_work_are_undefined(self):
        for counts in ([], [0], [0, 0, 0]):
            result = runner.fairness(counts, 1)
            self.assertIsNone(result["jain"])
            self.assertIsNone(result["ratio"])
            self.assertIsNone(result["cv"])

    def test_uniform_and_uneven_worker_rates(self):
        equal = runner.fairness([50]*4, 2)
        self.assertEqual(equal["jain"], 1)
        self.assertEqual(equal["median_s"], 25)
        self.assertEqual(equal["cv"], 0)
        skew = runner.fairness([1, 3], 2)
        self.assertEqual(skew["ratio"], 3)
        self.assertEqual(skew["cv"], .5)
        self.assertAlmostEqual(skew["jain"], .8)
        self.assertEqual(runner.fairness([0, 9], 3)["jain"], .5)

    def test_sequence_offsets_and_scheduled_delay(self):
        file = io.BytesIO(b"".join(struct.pack("<QQQ", i, i+7, i+21) for i in range(5)))
        sample = runner.sample(file, 2, 2)
        self.assertEqual(sample["sent_ns"], 10)
        self.assertEqual(sample["delay_ns"], 7)
        self.assertEqual(sample["arrival_ns"], 21)

    def test_merge_histograms_and_exclude_control(self):
        rows = [{"completed": 1}, {"completed": 2}]
        ports = {11:(0,0), 12:(1,1)}
        bins = [1]+[0]*31
        other = [0, 0, 2]+[0]*29
        file = io.BytesIO(struct.pack("<QQQ", 1, 1, 20)*3)
        data = dict(LOCK=[[11,1,1,1,1,1,bins,bins],[12,2,8,4,8,4,other,other]],
                    TAIL=[[11,0,[0]*6],[12,1,[0]*6]],
                    EVENT=[[9,1,1234,5,5,"GET"],[12,2,11,4,4,"GET"]])
        events, hist = runner.aggregate_locks(data, rows, ports, 5, file)
        self.assertEqual(hist[:3], [1,0,2])
        self.assertEqual(len(events), 1)
        self.assertEqual(events[0]["residual_ns"], 11)
        self.assertEqual(events[0]["worker"], 1)
        data["EVENT"].append(data["EVENT"][-1])
        with self.assertRaises(ValueError):
            runner.aggregate_locks(data, rows, ports, 5, file)

    def test_deadline_drain_and_expired_arrivals(self):
        spec = (1,1,"get","plain",1000,300)
        data = {"WORKER":[[0,12,2,0,15,20,20,20,0]],"RUN":[[301000000,2,0,1]]}
        for label in ("LATENCY","DISPATCH","ARRIVAL"):
            data[label] = [[10,15,5,10,20,20,20,20,20,20,[0]*9]]
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            file=directory/"samples"
            file.write_bytes(struct.pack("<QQQ",0,0,10)*2)
            runner.summarize(directory,1,spec,100,data,{}, {},file)
            row,=report.read(directory,"runs")
            self.assertEqual(row["outstanding_at_deadline"],1)
            self.assertEqual(row["dropped"],298)
            self.assertEqual(row["samples"]+row["dropped"],300)
            self.assertAlmostEqual(row["throughput"],2/.301)
            data["RUN"][0][2]=1
            with self.assertRaises(ValueError):
                runner.summarize(directory,2,spec,100,data,{}, {},file)

    def test_matrix_is_balanced_and_report_rejects_missing_runs(self):
        specs=list(runner.matrix(False))
        self.assertEqual(len(specs),111)
        first = [s[3] for s in specs if s[1]==64 and s[2]=="get"]
        self.assertEqual(set(first[::3]),{"plain","trace","nodelay"})
        with self.assertRaises(ValueError):
            report.validate([],{},False)

    def test_structured_csv_and_log_chart(self):
        with tempfile.TemporaryDirectory() as tmp:
            directory=Path(tmp)
            runner.append(directory,"points",[{"id":1,"count":10}])
            runner.append(directory,"points",[{"id":2,"count":3}])
            self.assertEqual(len(report.read(directory,"points")),2)
            chart=directory/"test.svg"
            report.chart(chart,"GET & PING","fixture",[1,4],{"GET":[[1,2,3],[100,200,300]]},
                         "Latency (µs)",log=True)
            self.assertEqual(len(ET.parse(chart).findall(".//{*}circle")),2)


if __name__=="__main__":
    unittest.main()
