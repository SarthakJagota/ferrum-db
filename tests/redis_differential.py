"""Compare FerrumDB with a real Redis server, reply byte for reply byte.

Needs only the standard library, a release build of FerrumDB and a redis-server
executable. Both servers are private, bound to 127.0.0.1 and stopped afterwards:

    python3 -B tests/redis_differential.py --redis-server /path/to/redis-server

Every case must produce the same bytes on both servers, unless the case records
an exact expected reply for each. An unrecorded difference fails the run, and so
does a recorded difference that no longer occurs.
"""

import argparse
import os
import random
import re
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MAX, MIN = str(2**63 - 1), str(-(2**63))
LIMIT = 16 * 1024 * 1024


def encode(args):
    parts = [a if isinstance(a, bytes) else str(a).encode() for a in args]
    return b"*%d\r\n" % len(parts) + b"".join(b"$%d\r\n%s\r\n" % (len(p), p) for p in parts)


class Client:
    def __init__(self, port):
        self.socket = socket.create_connection(("127.0.0.1", port), timeout=20)
        self.input = self.socket.makefile("rb")

    def close(self):
        self.input.close()
        self.socket.close()

    def send(self, data):
        self.socket.sendall(data)

    def reply(self):
        """One complete reply as raw bytes, or None at end of stream."""
        try:
            line = self.input.readline()
        except ConnectionError:
            return None
        if not line:
            return None
        kind, size = line[:1], line[1:].strip()
        if kind == b"$" and size != b"-1":
            return line + self.input.read(int(size) + 2)
        if kind == b"*" and size != b"-1":
            return line + b"".join(self.reply() for _ in range(int(size)))
        return line

    def command(self, *args):
        self.send(encode(args))
        return self.reply()


@contextmanager
def launched(command, port_of, directory):
    log = Path(directory) / f"{Path(command[0]).name}-{time.time_ns()}.log"
    with log.open("wb") as output:
        process = subprocess.Popen(command, stdout=output, stderr=subprocess.STDOUT, cwd=directory)
    try:
        deadline = time.monotonic() + 15
        while True:
            port = port_of(log.read_text(encoding="utf-8", errors="replace"))
            if port:
                try:
                    probe = Client(port)
                    ready = probe.command("PING") == b"+PONG\r\n"
                    probe.close()
                    if ready:
                        break
                except OSError:
                    pass
            if process.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError(f"{command[0]} did not start: {log.read_text(errors='replace')[-600:]}")
            time.sleep(0.02)
        yield port
    finally:
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=10)


def free_port():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def ferrumdb(directory, engine, *options):
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = target / "release" / ("ferrumdb.exe" if os.name == "nt" else "ferrumdb")

    def port_of(text):
        found = re.search(r"Listening on 127\.0\.0\.1:(\d+)\s", text)
        return int(found.group(1)) if found else None

    return launched([str(binary), "--port", "0", "--engine", engine, *options], port_of, directory)


def redis(binary, directory, *options):
    port = free_port()
    command = [str(Path(binary).resolve()), "--port", str(port), "--bind", "127.0.0.1",
               "--save", "", "--appendonly", "no", "--dir", str(directory), *options]
    return launched(command, lambda _: port, directory)


class Differs:
    """Exact replies expected from each server, with the reason they differ."""

    def __init__(self, ferrumdb, redis, reason):
        self.replies, self.reason = (ferrumdb, redis), reason


def err(text):
    return b"-" + text.encode() + b"\r\n"


OK, NIL, SYNTAX = b"+OK\r\n", b"$-1\r\n", err("ERR syntax error")
NOT_INTEGER = err("ERR value is not an integer or out of range")
DUPLICATE = "FerrumDB rejects every duplicate SET option"
UNKNOWN = "FerrumDB does not echo the name or arguments of an unknown command"


def cases():
    """(name, steps). A step is a command, or (command, Differs)."""
    key = b"k\0\xff\r\n"
    yield "ping and echo", [
        ["PING"], ["ping", b"\0\r\n\xff"], ["PING", ""], ["PING", "a", "b"],
        ["ECHO", b"\xff\0"], ["eChO", ""], ["ECHO"], ["ECHO", "a", "b"]]
    yield "arity", [[name] for name in
                    ("GET", "SET", "DEL", "EXISTS", "MSET", "MGET", "INCR", "DECR", "INCRBY", "DECRBY",
                     "APPEND", "STRLEN", "EXPIRE", "PEXPIRE", "TTL", "PTTL", "PERSIST")] + [
        ["GET", "a", "b"], ["SET", "a"], ["MSET", "a"], ["MSET", "a", "1", "b"], ["INCR", "a", "b"],
        ["INCRBY", "a"], ["DECRBY", "a", "1", "2"], ["APPEND", "a"], ["STRLEN", "a", "b"],
        ["DBSIZE", "x"], ["EXPIRE", "a"], ["TTL", "a", "b"], ["PERSIST", "a", "b"], ["SAVE", "x"]]
    yield "strings", [
        ["GET", key], ["SET", key, b"\0\r\n"], ["GET", key], ["STRLEN", key], ["GET", key.upper()],
        ["APPEND", key, b"\xff"], ["APPEND", key, ""], ["GET", key], ["APPEND", "fresh", ""],
        ["EXISTS", "fresh"], ["STRLEN", "fresh"], ["STRLEN", "missing"], ["SET", "", ""], ["GET", ""],
        ["DBSIZE"], ["DEL", "", "", "fresh", "missing"], ["DBSIZE"]]
    yield "multiple keys", [
        ["MSET", "a", "1", "b", "", "a", "2"], ["MGET", "a", "b", "x", "a"], ["EXISTS", "a", "a", "x", "b"],
        ["DEL", "a", "a", "x"], ["MGET", "a", "b"], ["MSET", "a", "9", "b"], ["GET", "a"]]
    yield "set conditions", [
        ["SET", "k", "1", "XX"], ["GET", "k"], ["SET", "k", "1", "nx"], ["SET", "k", "2", "NX"], ["GET", "k"],
        ["SET", "k", "3", "xX"], ["GET", "k"], ["SET", "k", "4", "NX", "XX"], ["SET", "k", "4", "WAT"],
        ["SET", "k", "4", ""], ["GET", "k"],
        (["SET", "k", "5", "XX", "XX"], Differs(SYNTAX, OK, DUPLICATE)),
        (["SET", "k", "5", "GET"], Differs(SYNTAX, b"$1\r\n5\r\n", "FerrumDB has no SET ... GET"))]
    yield "set expiration", [
        ["SET", "k", "1", "EX", "100"], ["TTL", "k"], ["SET", "k", "2", "KEEPTTL"], ["TTL", "k"],
        ["SET", "k", "3"], ["TTL", "k"], ["SET", "k", "4", "PX", "100000", "XX"], ["PTTL", "k"],
        ["SET", "k", "5", "XX", "px", "100000"], ["SET", "k", "x", "NX", "EX", "1"], ["GET", "k"],
        ["SET", "k", "6", "EXAT", "99999999999"], ["SET", "k", "6", "PXAT", "99999999999000"],
        ["SET", "k", "7", "EX"], ["SET", "k", "7", "EX", "abc"], ["SET", "k", "7", "EX", "0"],
        ["SET", "k", "7", "PX", "-1"], ["SET", "k", "7", "EXAT", "0"], ["SET", "k", "7", "PXAT", "-5"],
        ["SET", "k", "7", "EX", MAX], ["SET", "k", "7", "PX", MAX], ["SET", "k", "7", "EXAT", MAX],
        ["SET", "k", "7", "EX", "1.5"], ["SET", "k", "7", "EX", "+5"], ["SET", "k", "7", "EX", "05"],
        ["SET", "k", "7", "EX", "1", "PX", "1"], ["SET", "k", "7", "EX", "1", "KEEPTTL"],
        ["SET", "k", "7", "KEEPTTL", "PXAT", "1"], ["GET", "k"],
        ["SET", "k", "8", "PXAT", "1"], ["GET", "k"], ["EXISTS", "k"], ["DBSIZE"],
        ["SET", "k", "9", "KEEPTTL", "NX"], ["TTL", "k"],
        (["SET", "k", "a", "EX", "100", "EX", "200"], Differs(SYNTAX, OK, DUPLICATE)),
        (["SET", "k", "a", "KEEPTTL", "KEEPTTL"], Differs(SYNTAX, OK, DUPLICATE))]
    yield "option errors come before conditions", [
        ["SET", "k", "1", "XX", "EX", "0"], ["SET", "k", "1", "XX", "EX", "abc"],
        ["SET", "k", "1", "EX", "abc", "WAT"], ["SET", "k", "1", "EX", "0", "WAT"], ["GET", "k"]]
    yield "integers", [
        ["INCR", "n"], ["INCRBY", "n", "41"], ["DECR", "n"], ["DECRBY", "n", "-9"], ["INCRBY", "n", "-60"],
        ["GET", "n"], ["SET", "n", MAX], ["INCR", "n"], ["INCRBY", "n", "0"], ["GET", "n"],
        ["SET", "n", MIN], ["DECR", "n"], ["DECRBY", "n", MIN], ["INCRBY", "n", MIN], ["GET", "n"],
        ["INCRBY", "n", "9223372036854775808"], ["INCRBY", "n", MAX], ["GET", "n"],
        ["SET", "n", "0"], ["DECRBY", "n", MIN], ["INCRBY", "n", MIN], ["GET", "n"]]
    for text in ("", " 1", "1 ", "+1", "01", "-0", "00", "1.0", "1e3", "0x1", "-", "abc", b"1\0"):
        yield f"integer text {text!r}", [
            ["SET", "n", text], ["INCR", "n"], ["GET", "n"], ["SET", "n", "5"], ["INCRBY", "n", text],
            ["DECRBY", "n", text], ["EXPIRE", "n", text], ["GET", "n"]]
    yield "integers keep deadlines", [
        ["SET", "n", "1", "EX", "100"], ["INCR", "n"], ["TTL", "n"], ["APPEND", "n", "0"], ["TTL", "n"],
        ["MSET", "n", "1"], ["TTL", "n"]]
    yield "expire", [
        ["EXPIRE", "k", "10"], ["TTL", "k"], ["PTTL", "k"], ["PERSIST", "k"], ["SET", "k", "v"], ["TTL", "k"],
        ["PTTL", "k"], ["PERSIST", "k"], ["EXPIRE", "k", "100"], ["TTL", "k"], ["PERSIST", "k"], ["PERSIST", "k"],
        ["PEXPIRE", "k", "100000"], ["PTTL", "k"], ["EXPIRE", "k", "abc"], ["EXPIRE", "k", MAX],
        ["PEXPIRE", "k", MAX], ["EXPIRE", "k", MIN], ["PEXPIRE", "k", MIN], ["GET", "k"]]
    for name, scale in (("EXPIRE", 1), ("PEXPIRE", 1000)):
        yield f"{name} conditions", [
            ["SET", "k", "v"], [name, "k", 100 * scale, "GT"], [name, "k", 100 * scale, "XX"], ["TTL", "k"],
            [name, "k", 100 * scale, "LT"], [name, "k", 200 * scale, "NX"], [name, "k", 200 * scale, "LT"],
            [name, "k", 200 * scale, "gt"], ["TTL", "k"], [name, "k", 50 * scale, "GT"],
            [name, "k", 50 * scale, "XX", "LT"], [name, "k", 60 * scale, "XX", "GT"],
            [name, "k", 60 * scale, "XX", "XX"], ["TTL", "k"], [name, "k", 1, "NX", "XX"],
            [name, "k", 1, "NX", "GT"], [name, "k", 1, "NX", "LT"], [name, "k", 1, "GT", "LT"],
            [name, "missing", 1, "GT", "LT"], [name, "missing", "abc", "GT"], [name, "missing", 1, "XX"],
            [name, "k", 0, "GT"], ["EXISTS", "k"], [name, "k", 0, "LT"], ["EXISTS", "k"], ["DBSIZE"],
            ["SET", "k", "v"], [name, "k", -1, "NX"], ["GET", "k"], ["SET", "k", "v"], [name, "k", -5], ["DBSIZE"]]
    yield "unsupported expire option", [
        (["EXPIRE", "k", "1", "WAT"], Differs(err("ERR unsupported expiration option"),
                                              err("ERR Unsupported option WAT"),
                                              "FerrumDB does not echo the option"))]
    yield "errors never change data", [
        ["SET", "k", "text"], ["INCR", "k"], ["INCRBY", "k", "x"], ["DECRBY", "k", "1"], ["GET", "k"],
        ["DBSIZE"], ["DEL"], ["DBSIZE"]]
    yield "info keyspace", [
        ["INFO", "KEYSPACE"], ["SET", "k", "v"], ["INFO", "nothing"],
        (["INFO", "keyspace"], Differs(b"$44\r\n# Keyspace\r\ndb0:keys=1,expires=0,avg_ttl=0\r\n\r\n",
                                       b"$56\r\n# Keyspace\r\ndb0:keys=1,expires=0,avg_ttl=0,subexpiry=0\r\n\r\n",
                                       "Redis reports hash-field expiration"))]


def protocol_cases():
    """(name, raw bytes, replies or Differs). A final None is a closed connection."""
    own_text = "FerrumDB uses one protocol error text"
    refused = [err("ERR protocol error"), None]
    ping, pong = encode(["PING"]), b"+PONG\r\n"

    def redis_error(text):
        return [err("ERR Protocol error: " + text), None]

    yield "pipeline", ping * 3 + encode(["ECHO", "x"]), [pong] * 3 + [b"$1\r\nx\r\n"]
    yield "unknown command", encode(["NOPE", "x"]) + ping, Differs(
        [err("ERR unknown command"), pong],
        [err("ERR unknown command 'NOPE', with args beginning with: 'x' "), pong], UNKNOWN)
    yield "inline request", b"PING\r\n", Differs(refused, [pong], "FerrumDB has no inline requests")
    yield "empty array", b"*0\r\n" + ping, Differs(
        [err("ERR expected a bulk string command name"), pong], [pong], "Redis ignores an empty array")
    yield "null array", b"*-1\r\n" + ping, Differs(
        [err("ERR expected a command array"), pong], [pong], "Redis ignores a null array")
    yield "integer argument", b"*2\r\n$4\r\nPING\r\n:1\r\n", Differs(
        [err("ERR arguments must be bulk strings")], redis_error("expected '$', got ':'"),
        "FerrumDB decodes the whole frame and keeps the connection")
    for name, data, text in (("bad array length", b"*x\r\n", "invalid multibulk length"),
                             ("bad bulk length", b"*1\r\n$x\r\n", "invalid bulk length"),
                             ("negative bulk length", b"*1\r\n$-5\r\n", "invalid bulk length"),
                             ("huge bulk length", b"*1\r\n$%d\r\n" % 2**40, "invalid bulk length")):
        yield name, data, Differs(refused, redis_error(text), own_text)


def same(command, ours, theirs):
    """Equal bytes. Live TTL and PTTL replies may differ by up to five seconds."""
    if command[0] in ("TTL", "PTTL") and all(r and re.fullmatch(rb":[1-9]\d*\r\n", r) for r in (ours, theirs)):
        return abs(int(ours[1:]) - int(theirs[1:])) <= (5 if command[0] == "TTL" else 5000)
    return ours == theirs


def compare_cases(ours, theirs, show):
    count, differences, failures = 0, [], []
    for name, steps in cases():
        # Every case starts from an empty database. FerrumDB has no FLUSHALL.
        for client in (ours, theirs):
            reset(client)
        for step in steps:
            command, differs = step if isinstance(step, tuple) else (step, None)
            replies = tuple(c.command(*command) for c in (ours, theirs))
            count += 1
            if show:
                print(name, command, *replies, sep="\n    ")
            if differs:
                differences.append((name, command, differs.reason))
            if replies != differs.replies if differs else not same(command, *replies):
                failures.append((name, command, replies, differs.replies if differs else "equal replies"))
    return count, differences, failures


KNOWN = [b"", b"k", b"n", b"a", b"b", b"x", b"fresh", b"missing", b"k\0\xff\r\n"]


def reset(client):
    client.command("DEL", *KNOWN)
    if client.command("DBSIZE") != b":0\r\n":
        raise AssertionError("a case left an unlisted key behind")


def exchange(port, data):
    """Everything returned before a short silence or the end of the stream."""
    client = Client(port)
    client.socket.settimeout(0.4)
    client.send(data)
    replies = []
    while True:
        try:
            replies.append(client.reply())
        except TimeoutError:
            break
        if replies[-1] is None:
            break
    client.close()
    return replies


def compare_protocol(ports, show):
    count, differences, failures = 0, [], []
    for name, data, expected in protocol_cases():
        replies = tuple(exchange(port, data) for port in ports)
        count += 1
        if show:
            print(name, data[:60], *replies, sep="\n    ")
        wanted = (expected, expected)
        if isinstance(expected, Differs):
            differences.append((name, data[:60], expected.reason))
            wanted = expected.replies
        if replies != wanted:
            failures.append((name, data[:60], replies, wanted))
    return count, differences, failures


def random_history(rng, length):
    # Every lifetime is unique. Repeating one makes GT and LT depend on whether
    # the clock ticked between two commands.
    spans = rng.sample(range(200, 9990, 10), 400)
    log = []
    while len(log) < length:
        command = random_command(rng, str(spans.pop()))
        log.append(command)
        if "PXAT" in command:
            # Redis 7.4 counts a key stored with a past deadline until it is touched.
            log.append(["EXISTS", command[1]])
    return log


def random_command(rng, live):
    key = rng.choice([b"a", b"b", b"n", b"k\0\xff\r\n"])
    text = rng.choice([b"", b"0", b"7", b"-3", b"x", b"\0\r\n\xff", MAX.encode(), MIN.encode(), b"01", b"10" * 40])
    number = rng.choice(["0", "1", "-1", "17", "-40", MAX, MIN, "x", ""])
    span = rng.choice(["-1", "0", live, live, live, MAX, "x"])
    options = rng.choice([[], [], ["NX"], ["XX"], ["GT"], ["LT"], ["XX", "GT"], ["XX", "LT"], ["NX", "GT"], ["GT", "LT"]])
    lifetime = rng.choice([[], [], ["EX", span], ["PX", span + "000" if span.isdigit() else span], ["KEEPTTL"],
                           ["PXAT", "1"], ["EXAT", "99999999999"]])
    condition = rng.choice([[], [], ["NX"], ["XX"]])
    return rng.choice([
        ["GET", key], ["GET", key], ["SET", key, text], ["SET", key, text, *condition, *lifetime],
        ["SET", key, text, *lifetime, *condition], ["DEL", key], ["DEL", key, b"a", key], ["EXISTS", key, b"b", key],
        ["MSET", key, text, b"b", b"5", key, b"6"], ["MGET", key, b"x", b"a", key], ["INCR", key], ["DECR", key],
        ["INCRBY", key, number], ["DECRBY", key, number], ["APPEND", key, text], ["STRLEN", key], ["DBSIZE"],
        ["EXPIRE", key, span, *options], ["PEXPIRE", key, span + "000" if span.isdigit() else span, *options],
        ["TTL", key], ["PTTL", key], ["PERSIST", key], ["MSET", key], ["INCR"]])


def compare_random(ours, theirs, histories, seed):
    count = 0
    for history in range(histories):
        rng = random.Random(f"{seed}:{history}")
        for client in (ours, theirs):
            reset(client)
        log = random_history(rng, 120)
        wire = b"".join(map(encode, log))
        for client in (ours, theirs):
            client.send(wire)
        for index, command in enumerate(log):
            replies = [c.reply() for c in (ours, theirs)]
            count += 1
            if not same(command, *replies):
                recent = "\n".join(map(repr, log[max(0, index - 8):index + 1]))
                raise AssertionError(f"history {history} of seed {seed}, step {index}: {replies}\n{recent}")
    return count


def compare_large(ours, theirs):
    value = random.Random(5).randbytes(LIMIT)
    steps = [["SET", "k", value], ["STRLEN", "k"], ["GET", "k"], ["DEL", "k"]]
    for command in steps:
        if ours.command(*command) != theirs.command(*command):
            raise AssertionError(f"16 MiB {command[0]} differs")
    return len(steps)


def compare_memory_limit(binary, directory, engine):
    """An unmeetable limit makes both servers reject growth with the same error."""
    with ferrumdb(directory, engine, "--maxmemory", "1") as port, \
            redis(binary, directory, "--maxmemory", "1") as other:
        clients = [Client(port), Client(other)]
        steps = [["SET", "k", "value"], ["MSET", "a", "1", "b", "2"], ["APPEND", "k", "x"], ["INCR", "n"],
                 ["GET", "k"], ["DEL", "k"], ["DBSIZE"], ["PING"]]
        for command in steps:
            replies = [c.command(*command) for c in clients]
            if replies[0] != replies[1]:
                raise AssertionError(f"maxmemory {command}: {replies}")
        for client in clients:
            client.close()
    return len(steps)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--redis-server", required=True, help="path to a redis-server executable")
    parser.add_argument("--histories", type=int, default=400)
    parser.add_argument("--seed", type=int, default=20261229)
    parser.add_argument("--show", action="store_true", help="print every reply")
    options = parser.parse_args()
    version = subprocess.run([options.redis_server, "--version"], capture_output=True, text=True, check=True)
    print(version.stdout.strip())
    failed = False
    for engine in ("mutex", "dedicated"):
        with tempfile.TemporaryDirectory(prefix="ferrumdb-differential-") as directory:
            with ferrumdb(directory, engine) as port, redis(options.redis_server, directory) as other:
                clients = [Client(port), Client(other)]
                fixed, differences, failures = compare_cases(*clients, options.show)
                raw, more, wrong = compare_protocol((port, other), options.show)
                failures += wrong
                for failure in failures:
                    failed = True
                    print("DIFFERENT", *failure, sep="\n    ")
                histories = 0 if failures else compare_random(*clients, options.histories, options.seed)
                large = compare_large(*clients)
                for client in clients:
                    client.close()
            limited = compare_memory_limit(options.redis_server, directory, engine)
        print(f"{engine}: {fixed} fixed, {raw} raw protocol, {histories} random, {large} large-value and "
              f"{limited} maxmemory comparisons, {len(differences) + len(more)} recorded differences")
    if not failed:
        for name, command, reason in differences + more:
            print(f"  recorded difference in {name}: {command!r}. {reason}")
    if failed:
        raise SystemExit("unrecorded differences found")


if __name__ == "__main__":
    main()
