"""Bounded RESP2 reply parsing for the standard-library demonstration."""

import io
import sys
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "examples"))
import database_client as demo


class ShortReader(io.BytesIO):
    def readinto(self, buffer):
        return super().readinto(memoryview(buffer)[:1])


class ReplyTests(unittest.TestCase):
    def test_info_bulk_preserves_headers_and_next_reply(self):
        body = b"# Server\r\ntcp_port:6380\r\n\r\n# Keyspace\r\n"
        reader = io.BytesIO(b"$" + str(len(body)).encode() + b"\r\n" + body + b"\r\n+PONG\r\n")
        client = Mock()
        with patch("sys.stdout", new_callable=io.StringIO) as output:
            demo.show_info(client, reader, "filtered", b"KEYSPACE", b"server", b"SERVER")
        client.sendall.assert_called_once_with(demo.request(b"INFO", b"KEYSPACE", b"server", b"SERVER"))
        self.assertEqual(output.getvalue(), "filtered\n# Server\ntcp_port:6380\n\n# Keyspace\n")
        self.assertEqual(demo.read_reply(reader), "+PONG")

    def test_info_rejects_non_bulk_or_unexpected_sections(self):
        for wire in (b"-ERR unknown command\r\n", b"$0\r\n\r\n", b"$12\r\n# Keyspace\r\n\r\n"):
            with self.subTest(wire=wire), self.assertRaises(ValueError):
                demo.show_info(Mock(), io.BytesIO(wire), "memory", b"MEMORY")

    def test_one_byte_reads_preserve_array_positions_and_pipeline_boundaries(self):
        wire = (b"*6\r\n+OK\r\n-ERR syntax error\r\n:2\r\n$-1\r\n$0\r\n\r\n"
                b"*2\r\n$4\r\n\x00\xff\r\n\r\n*-1\r\n+PONG\r\n")
        with io.BufferedReader(ShortReader(wire)) as reader:
            self.assertEqual(demo.read_reply(reader),
                             ["+OK", "-ERR syntax error", 2, None, b"", [b"\x00\xff\r\n", None]])
            self.assertEqual(demo.read_reply(reader), "+PONG")

    def test_lengths_depth_and_headers_are_rejected_before_reading_bodies(self):
        for wire in (b"$16777217\r\n", b"*65537\r\n", b"*1\r\n" * 65,
                     b"+" + b"x" * 65537 + b"\r\n", b"$-2\r\n", b"*1_0\r\n",
                     b":9223372036854775808\r\n", b"?abc\r\n"):
            with self.subTest(wire=wire[:20]), self.assertRaises(ValueError):
                demo.read_reply(io.BytesIO(wire))

    def test_truncated_arrays_and_bulk_terminators(self):
        for wire in (b"*2\r\n:1\r\n", b"$3\r\nab", b"$1\r\nx\r!", b"+OK\r"):
            with self.subTest(wire=wire), self.assertRaises(EOFError):
                demo.read_reply(io.BytesIO(wire))

    def test_siblings_share_wire_and_node_budgets_but_next_reply_starts_fresh(self):
        reply = b"*2\r\n$1\r\nx\r\n$-1\r\n"
        with patch.object(demo, "MAX_REPLY", len(reply) - 1):
            with self.assertRaises(ValueError):
                demo.read_reply(io.BytesIO(reply))
        with patch.object(demo, "MAX_NODES", 2):
            with self.assertRaises(ValueError):
                demo.read_reply(io.BytesIO(reply))
        with patch.object(demo, "MAX_REPLY", len(reply)), patch.object(demo, "MAX_NODES", 3):
            reader = io.BytesIO(reply * 2)
            for _ in range(2):
                self.assertEqual(demo.read_reply(reader), [b"x", None])


if __name__ == "__main__":
    unittest.main()
