"""Exercise FerrumDB's RESP2 database commands using temporary demo keys."""

import argparse
import socket
import sys
from uuid import uuid4

from resp2_client import request

TIMEOUT = 5
MAX_LINE = 64 * 1024
MAX_BULK = 16 * 1024 * 1024
MAX_ELEMENTS = 65_536
MAX_DEPTH = 64
MAX_NODES = 100_000
MAX_REPLY = 32 * 1024 * 1024


def number(body):
    """Reject whitespace, underscores and unbounded decimal conversions."""
    if len(body) > 20 or not body.removeprefix(b"-").isdigit():
        raise ValueError("invalid RESP2 number")
    value = int(body)
    if not -(2**63) <= value < 2**63:
        raise ValueError("RESP2 integer out of range")
    return value


def read_reply(reader):
    """Read one bounded reply from a buffered socket. Both null forms map to None."""
    remaining = MAX_REPLY
    nodes = MAX_NODES

    def parse(depth):
        nonlocal remaining, nodes
        if nodes == 0:
            raise ValueError("too many reply elements")
        nodes -= 1
        line = reader.readline(min(MAX_LINE + 3, remaining) + 1)
        remaining -= len(line)
        if remaining < 0 or len(line) > MAX_LINE + 3:
            raise ValueError("reply header exceeds limit")
        if not line.endswith(b"\r\n"):
            raise EOFError("incomplete RESP2 header")
        kind, body = line[:1], line[1:-2]
        if b"\r" in body or b"\n" in body:
            raise ValueError("invalid RESP2 line")
        if kind in (b"+", b"-"):
            return line[:-2].decode("utf-8")
        if kind == b":":
            return number(body)
        if kind not in (b"$", b"*"):
            raise ValueError(f"unexpected reply type {kind!r}")
        if body == b"-1":
            return None
        if not body.isdigit():
            raise ValueError("invalid RESP2 length")
        size = number(body)
        if kind == b"*":
            if depth >= MAX_DEPTH or size > min(MAX_ELEMENTS, nodes):
                raise ValueError("array exceeds reply limits")
            return [parse(depth + 1) for _ in range(size)]
        if size > MAX_BULK or size + 2 > remaining:
            raise ValueError("bulk string exceeds reply limits")
        remaining -= size + 2
        # BufferedReader.read fills the requested length across short socket reads.
        data = reader.read(size)
        if len(data) != size or reader.read(2) != b"\r\n":
            raise EOFError("incomplete bulk string or missing terminator")
        return data

    return parse(0)


def check(reader, label, expected):
    actual = read_reply(reader)
    if actual != expected:
        raise ValueError(f"{label} expected {expected!r}, received {actual!r}")
    print(f"{label} -> {actual!r}")


def show_info(client, reader, label, *sections):
    """Display the returned bulk payload, checking section selection and order."""
    client.sendall(request(b"INFO", *sections))
    body = read_reply(reader)
    if not isinstance(body, bytes):
        raise ValueError(f"{label} expected an INFO bulk string")
    supported = (b"Server", b"Clients", b"Memory", b"Stats", b"Keyspace", b"Persistence")
    names = {name.upper() for name in sections}
    all_sections = not names or bool(names & {b"ALL", b"DEFAULT", b"EVERYTHING"})
    expected = [name for name in supported if all_sections or name.upper() in names]
    headers = [line[2:] for line in body.split(b"\r\n") if line.startswith(b"# ")]
    if headers != expected:
        raise ValueError(f"{label} expected {expected!r}, received {headers!r}")
    print(label)
    print(body.decode("ascii").replace("\r\n", "\n"), end="")


def main(port):
    address = ("127.0.0.1", port)
    prefix = b"ferrumdb:demo:" + uuid4().hex.encode("ascii") + b":"
    name, blob, empty = (prefix + k for k in (b"name", b"blob", b"empty"))
    missing = prefix + b"missing"
    counter = prefix + b"counter"
    text = prefix + b"text"
    keys = (name, blob, empty, missing, counter, text)
    accent = "é".encode("utf-8")
    crab = "🦀".encode("utf-8")
    baseline = None
    binary = b"\x00\xff\r\n\x80"
    try:
        with socket.create_connection(address, TIMEOUT) as client, client.makefile("rb") as reader:
            show_info(client, reader, "A INFO before insertion")
            client.sendall(request(b"PING"))
            check(reader, "A PING", "+PONG")
            client.sendall(request(b"EXISTS", *keys))
            check(reader, "A demo keys already present", 0)
            client.sendall(request(b"DBSIZE"))
            initial = read_reply(reader)
            if not isinstance(initial, int) or initial < 0:
                raise ValueError("unexpected DBSIZE reply")
            baseline = initial
            print(f"A initial DBSIZE -> {baseline}")
            client.sendall(request(b"APPEND", text, accent))
            check(reader, "A APPEND new UTF-8 string", 2)
            client.sendall(request(b"DBSIZE"))
            check(reader, "A DBSIZE after insertion", baseline + 1)
            client.sendall(request(b"APPEND", text, crab))
            check(reader, "A APPEND more UTF-8 bytes", 6)
            client.sendall(request(b"STRLEN", text))
            check(reader, "A Unicode STRLEN", 6)
            client.sendall(request(b"APPEND", empty, b""))
            check(reader, "A APPEND empty to missing", 0)
            client.sendall(request(b"DBSIZE"))
            check(reader, "A DBSIZE after empty insertion", baseline + 2)
            client.sendall(request(b"SET", name, b"Sarthak"))
            check(reader, "A SET name", "+OK")
            client.sendall(request(b"GET", name))
            check(reader, "A GET name", b"Sarthak")
            client.sendall(request(b"MSET", blob, b"old", empty, b"", blob, binary))
            check(reader, "A MSET with duplicate", "+OK")
            client.sendall(request(b"DECR", counter))
            check(reader, "A DECR missing counter", -1)
            show_info(client, reader, "A INFO MEMORY after insertion", b"MEMORY")
            show_info(client, reader, "A INFO KEYSPACE after insertion", b"KEYSPACE")

        with socket.create_connection(address, TIMEOUT) as client, client.makefile("rb") as reader:
            client.sendall(request(b"GET", name))
            check(reader, "B GET after reconnect", b"Sarthak")
            pipeline = [
                ((b"MGET", blob, missing, empty, blob), "MGET after reconnect",
                 [binary, None, b"", binary]),
                ((b"GET", text), "GET appended bytes after reconnect", accent + crab),
                ((b"APPEND", blob, binary), "APPEND binary", len(binary) * 2),
                ((b"GET", blob), "GET binary concatenation", binary * 2),
                ((b"SET", text, b"10"), "overwrite text", "+OK"),
                ((b"DBSIZE",), "DBSIZE after overwrite", baseline + 5),
                ((b"APPEND", text, b"5"), "APPEND digit", 3),
                ((b"INCR", text), "INCR appended digits", 106),
                ((b"APPEND", text), "invalid APPEND",
                 "-ERR wrong number of arguments for 'append' command"),
                ((b"STRLEN", text), "STRLEN after error", 3),
                ((b"GET", text), "GET after invalid APPEND", b"106"),
                ((b"GET", counter), "GET counter after reconnect", b"-1"),
                ((b"INCR", counter), "INCR", 0),
                ((b"INCRBY", counter, b"-15"), "INCRBY -15", -15),
                ((b"DECRBY", counter, b"-5"), "DECRBY -5", -10),
                ((b"DECR", counter), "DECR", -11),
                ((b"INCRBY", counter, b"20"), "INCRBY 20", 9),
                ((b"MGET", counter, missing), "MGET counter and missing", [b"9", None]),
                ((b"INCRBY", counter, b"01"), "noncanonical operand",
                 "-ERR value is not an integer or out of range"),
                ((b"DECRBY", counter, b"-9223372036854775808"), "minimum decrement",
                 "-ERR decrement would overflow"),
                ((b"DECRBY", counter, b"2"), "DECRBY after errors", 7),
                ((b"SET", counter, b"9223372036854775807"), "SET maximum", "+OK"),
                ((b"INCR", counter), "INCR overflow", "-ERR increment or decrement would overflow"),
                ((b"GET", counter), "GET unchanged counter", b"9223372036854775807"),
                ((b"DECR", counter), "DECR after overflow", 9223372036854775806),
                ((b"INCR", name), "INCR nonnumeric value",
                 "-ERR value is not an integer or out of range"),
                ((b"GET", name), "GET unchanged name", b"Sarthak"),
                ((b"SET", name, b"Rust"), "overwrite name", "+OK"),
                ((b"SET", blob, binary), "SET binary", "+OK"),
                ((b"GET", blob), "GET binary", binary),
                ((b"SET", empty, b""), "SET empty", "+OK"),
                ((b"GET", empty), "GET empty", b""),
                ((b"EXISTS", name, name, blob, empty, missing), "EXISTS with duplicate", 4),
                ((b"SET", name, b"ignored", b"GET"), "unsupported SET option",
                 "-ERR syntax error"),
                ((b"GET", name), "GET after error", b"Rust"),
                ((b"MSET", name, b"bad", blob), "invalid MSET",
                 "-ERR wrong number of arguments for 'mset' command"),
                ((b"MGET", name, blob), "MGET after error", [b"Rust", binary]),
                ((b"SET", missing, b"ignored", b"XX"), "XX missing", None),
                ((b"SET", missing, b"new", b"nx"), "NX missing", "+OK"),
                ((b"SET", missing, b"ignored", b"NX"), "NX present", None),
                ((b"SET", missing, b"updated", b"Xx"), "XX present", "+OK"),
                ((b"MGET", missing, name, missing), "MGET after conditions",
                 [b"updated", b"Rust", b"updated"]),
                ((b"DBSIZE",), "DBSIZE before deletion", baseline + 6),
                ((b"DEL", name, name, blob), "DEL with duplicate", 2),
                ((b"DBSIZE",), "DBSIZE after deletion", baseline + 4),
                ((b"GET", name), "GET missing", None),
                ((b"ECHO", binary), "ECHO binary", binary),
            ]
            client.sendall(b"".join(request(*args) for args, _, _ in pipeline))
            for _, label, expected in pipeline:
                check(reader, f"B pipeline {label}", expected)
            show_info(client, reader, "B INFO STATS after pipeline", b"STATS")
            show_info(client, reader, "B INFO KEYSPACE SERVER", b"KEYSPACE", b"SERVER")
    finally:
        # Start cleanup only after confirming the unique keys were absent.
        if baseline is not None:
            with socket.create_connection(address, TIMEOUT) as client, client.makefile("rb") as reader:
                client.sendall(request(b"DEL", *keys))
                if read_reply(reader) not in range(len(keys) + 1):
                    raise ValueError("unexpected cleanup reply")
                client.sendall(request(b"EXISTS", *keys))
                check(reader, "Cleanup remaining keys", 0)
                client.sendall(request(b"DBSIZE"))
                check(reader, "Cleanup restored initial DBSIZE", baseline)
                show_info(client, reader, "Cleanup INFO MEMORY after deletion", b"MEMORY")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=6380)
    port = parser.parse_args().port
    try:
        main(port)
    except (OSError, EOFError, ValueError) as error:
        sys.exit(f"FerrumDB database check failed. {error}")
