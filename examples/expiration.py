"""Observe live and expired keys over RESP2 on a local FerrumDB server."""

import argparse
import socket
import time
from uuid import uuid4

from database_client import read_reply
from resp2_client import request


def demonstrate(port):
    key = f"ferrumdb:expiry-demo:{uuid4().hex}".encode("ascii")
    with socket.create_connection(("127.0.0.1", port), timeout=5) as client:
        with client.makefile("rb") as reader:
            def call(command, *args, show=True):
                client.sendall(request(command.encode("ascii"), key, *args))
                reply = read_reply(reader)
                if show:
                    # The displayed session name stands for a unique demo key.
                    label = " ".join([command, "session", *(arg.decode("ascii") for arg in args)])
                    print(f"{label} -> {reply!r}")
                return reply

            def expect(expected, command, *args):
                actual = call(command, *args)
                if actual != expected:
                    raise AssertionError(f"{command}: expected {expected!r}, received {actual!r}")

            def live_time(command, maximum):
                remaining = call(command)
                if type(remaining) is not int or not 0 < remaining <= maximum:
                    raise AssertionError(f"{command}: expected a live deadline, received {remaining!r}")
                return remaining

            expect("+OK", "SET", b"token", b"EX", b"60")
            before = live_time("TTL", 60)
            expect("+OK", "SET", b"new_token", b"KEEPTTL")
            live_time("TTL", before)
            expect("+OK", "SET", b"permanent")
            expect(-1, "TTL")

            expect("+OK", "SET", b"seconds", b"EXAT", str(int(time.time()) + 60).encode("ascii"))
            live_time("TTL", 60)
            expect("+OK", "SET", b"milliseconds", b"PXAT",
                   str(time.time_ns() // 1_000_000 + 60_000).encode("ascii"))
            live_time("PTTL", 60_000)

            expect("+OK", "SET", b"hello")
            expect(1, "EXPIRE", b"30", b"NX")
            expect(1, "PERSIST")
            expect(-1, "PTTL")

            expect("+OK", "SET", b"hello", b"PX", b"1500")
            expect(0, "PEXPIRE", b"1500", b"NX")
            expect(b"hello", "GET")
            live_time("PTTL", 1500)

            deadline = time.monotonic() + 5
            while call("PTTL", show=False) != -2:
                if time.monotonic() >= deadline:
                    raise TimeoutError("deadline did not expire within five seconds")
                time.sleep(0.025)
            expect(-2, "PTTL")
            expect(-2, "TTL")
            expect(None, "GET")
            expect(0, "PERSIST")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=6380)
    demonstrate(parser.parse_args().port)
