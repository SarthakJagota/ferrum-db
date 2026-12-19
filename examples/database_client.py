"""Exercise FerrumDB's six RESP2 commands using temporary demo keys."""

import socket
import sys
from uuid import uuid4

from resp2_client import request

ADDRESS = ("127.0.0.1", 6380)
TIMEOUT = 5


def read_reply(reader):
    """Parse one scalar reply from a buffered socket, retaining pipelined bytes."""
    line = reader.readline(128)
    if not line.endswith(b"\r\n"):
        raise EOFError("missing or oversized RESP2 header")
    kind, body = line[:1], line[1:-2]
    if kind in (b"+", b"-"):
        # Status and error lines are text. Bulk strings always stay binary.
        return line[:-2].decode("ascii")
    if kind == b":":
        return int(body)
    if kind != b"$":
        raise ValueError(f"unexpected reply type {kind!r}")
    size = int(body)
    if size == -1:
        return None
    if not 0 <= size <= 16 * 1024 * 1024:
        raise ValueError(f"invalid bulk length {size}")
    # BufferedReader.read fills the requested length across short socket reads.
    data = reader.read(size)
    if len(data) != size or reader.read(2) != b"\r\n":
        raise EOFError("incomplete bulk string or missing terminator")
    return data


def check(reader, label, expected):
    actual = read_reply(reader)
    if actual != expected:
        raise ValueError(f"{label} expected {expected!r}, received {actual!r}")
    print(f"{label} -> {actual!r}")


def main():
    prefix = b"ferrumdb:demo:" + uuid4().hex.encode("ascii") + b":"
    name, blob, empty = (prefix + k for k in (b"name", b"blob", b"empty"))
    missing = prefix + b"missing"
    binary = b"\x00\xff\r\n\x80"
    try:
        with socket.create_connection(ADDRESS, TIMEOUT) as client, client.makefile("rb") as reader:
            client.sendall(request(b"PING"))
            check(reader, "A PING", "+PONG")
            client.sendall(request(b"SET", name, b"Sarthak"))
            check(reader, "A SET name", "+OK")
            client.sendall(request(b"GET", name))
            check(reader, "A GET name", b"Sarthak")

        with socket.create_connection(ADDRESS, TIMEOUT) as client, client.makefile("rb") as reader:
            client.sendall(request(b"GET", name))
            check(reader, "B GET after reconnect", b"Sarthak")
            pipeline = [
                ((b"SET", name, b"Rust"), "overwrite name", "+OK"),
                ((b"SET", blob, binary), "SET binary", "+OK"),
                ((b"GET", blob), "GET binary", binary),
                ((b"SET", empty, b""), "SET empty", "+OK"),
                ((b"GET", empty), "GET empty", b""),
                ((b"EXISTS", name, name, blob, empty, missing), "EXISTS with duplicate", 4),
                ((b"SET", name, b"ignored", b"XX"), "unsupported SET option",
                 "-ERR wrong number of arguments for 'set' command"),
                ((b"GET", name), "GET after error", b"Rust"),
                ((b"DEL", name, name, missing, blob), "DEL with duplicate", 2),
                ((b"GET", name), "GET missing", None),
                ((b"ECHO", binary), "ECHO binary", binary),
            ]
            client.sendall(b"".join(request(*args) for args, _, _ in pipeline))
            for _, label, expected in pipeline:
                check(reader, f"B pipeline {label}", expected)
    finally:
        # A fresh connection can clean up even after a failed pipeline check.
        with socket.create_connection(ADDRESS, TIMEOUT) as client, client.makefile("rb") as reader:
            client.sendall(request(b"DEL", name, blob, empty))
            if read_reply(reader) not in (0, 1, 2, 3):
                raise ValueError("unexpected cleanup reply")
            client.sendall(request(b"EXISTS", name, blob, empty))
            check(reader, "Cleanup remaining keys", 0)


if __name__ == "__main__":
    try:
        main()
    except (OSError, EOFError, ValueError) as error:
        sys.exit(f"FerrumDB database check failed. {error}")
