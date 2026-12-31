"""Bounded black-box reliability checks for a release build. Standard library only.

    cargo build --release
    python -B tests/reliability.py                  # both engines, about two minutes
    python -B tests/reliability.py --only churn --engine mutex
    python -B tests/reliability.py --only mixed --seconds 600

Each check starts a private server on 127.0.0.1 with explicit limits and uses a
temporary directory. A failed expectation stops the run with a nonzero status.
"""

import argparse
import os
import random
import re
import shutil
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

from redis_differential import Client, encode

ROOT = Path(__file__).resolve().parents[1]
MIB = 1024 * 1024
SEED = 20261229


def binary():
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    return target / "release" / ("ferrumdb.exe" if os.name == "nt" else "ferrumdb")


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class Server:
    def __init__(self, engine, directory, *options, env=None):
        self.log = (Path(directory) / "server.log").open("ab")
        self.process = subprocess.Popen(
            [str(binary()), "--port", "0", "--engine", engine, "--interactive", *map(str, options)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log, text=True, cwd=directory,
            env={**os.environ, **(env or {})}, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        lines = [self.process.stdout.readline() for _ in range(2)]
        found = re.fullmatch(r"Listening on 127\.0\.0\.1:(\d+)\n", lines[1])
        if not found:
            self.close()
            raise RuntimeError(f"no loopback listener: {lines}")
        self.port = int(found.group(1))

    def client(self):
        return Client(self.port)

    def info(self, *sections):
        client = self.client()
        body = client.command("INFO", *sections).split(b"\r\n", 1)[1].decode()
        client.close()
        return dict(line.split(":", 1) for line in body.split("\r\n") if ":" in line)

    def stop(self):
        """Ask for a graceful shutdown and return its report line."""
        self.process.stdin.write("shutdown\n")
        self.process.stdin.flush()
        report = self.process.stdout.readline().strip()
        require(self.process.wait(timeout=20) == 0, f"exit status {self.process.returncode}: {report}")
        self.close()
        return report

    def kill(self):
        self.process.kill()
        self.close()

    def close(self):
        if self.process.poll() is None:
            self.process.kill()
        self.process.wait(timeout=10)
        self.process.stdin.close()
        self.process.stdout.close()
        self.log.close()


@contextmanager
def server(engine, *options, directory=None, env=None):
    with tempfile.TemporaryDirectory(prefix="ferrumdb-reliability-") as own:
        running = Server(engine, directory or own, *options, env=env)
        try:
            yield running
        finally:
            running.close()


def resources(pid):
    """Resident MiB and open handles, including threads, of our own child."""
    if os.name != "nt":
        status = Path(f"/proc/{pid}/status").read_text()
        resident = int(re.search(r"VmRSS:\s+(\d+)", status).group(1)) / 1024
        threads = int(re.search(r"Threads:\s+(\d+)", status).group(1))
        return resident, len(os.listdir(f"/proc/{pid}/fd")) + threads
    import ctypes
    from ctypes import wintypes as w

    class Counters(ctypes.Structure):
        _fields_ = [("size", w.DWORD), ("faults", w.DWORD)] + [
            (name, ctypes.c_size_t) for name in ("peak", "resident", "a", "b", "c", "d", "private", "e")]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.restype = w.HANDLE
    process = w.HANDLE(kernel.OpenProcess(0x1000, False, pid))
    try:
        counters, handles = Counters(), w.DWORD()
        counters.size = ctypes.sizeof(counters)
        if not (kernel.K32GetProcessMemoryInfo(process, ctypes.byref(counters), counters.size)
                and kernel.GetProcessHandleCount(process, ctypes.byref(handles))):
            raise ctypes.WinError(ctypes.get_last_error())
        return counters.resident / MIB, handles.value
    finally:
        kernel.CloseHandle(process)


def settled(probe, wanted, message, seconds=10):
    deadline = time.monotonic() + seconds
    while True:
        value = probe()
        if wanted(value):
            return value
        require(time.monotonic() < deadline, f"{message}: {value}")
        time.sleep(0.05)


def together(count, work):
    """Run work(i) on count threads that start at the same moment."""
    gate = threading.Barrier(count)

    def run(i):
        gate.wait(timeout=20)
        return work(i)

    with ThreadPoolExecutor(count) as pool:
        return [f.result(timeout=900) for f in [pool.submit(run, i) for i in range(count)]]


def integer(reply):
    require(reply is not None and reply[:1] == b":", f"expected an integer, received {reply!r}")
    return int(reply[1:])


def bulk(reply):
    require(reply is not None and reply[:1] == b"$", f"expected a bulk string, received {reply!r}")
    return None if reply == b"$-1\r\n" else reply.split(b"\r\n", 1)[1][:-2]


def array(reply):
    """Bulk members of a flat array."""
    header, rest = reply.split(b"\r\n", 1)
    members = []
    for _ in range(int(header[1:])):
        size, rest = rest.split(b"\r\n", 1)
        length = int(size[1:])
        members.append(None if length < 0 else rest[:length])
        rest = rest if length < 0 else rest[length + 2:]
    return members


def mixed(engine, options):
    """Every kind of command at once under a small budget with a live journal."""
    budget, clients = MIB, 8
    with tempfile.TemporaryDirectory(prefix="ferrumdb-reliability-") as directory:
        flags = ["--maxmemory", budget, "--maxmemory-policy", "allkeys-lru", "--appendonly", "yes",
                 "--aof-file", "mixed.aof", "--appendfsync", "everysec", "--max-clients", clients + 4]
        running = Server(engine, directory, *flags)
        samples, stop = [], threading.Event()
        try:
            end = time.monotonic() + options.seconds

            def observe():
                while not stop.wait(max(options.seconds / 20, 0.5)):
                    info = running.info("memory", "stats", "keyspace")
                    require(int(info["ferrumdb_accounted_memory_bytes"]) <= budget, "over budget")
                    require(running_compaction(running), "compaction failed")
                    samples.append((*resources(running.process.pid), int(info["ferrumdb_accounted_memory_bytes"])))

            def work(i):
                rng, client, done = random.Random(SEED + i), running.client(), 0
                model = {}
                while time.monotonic() < end:
                    key = b"%d:%d" % (i, rng.randrange(1500))
                    kind = rng.randrange(10)
                    if kind < 4:
                        value = bulk(client.command("GET", key))
                        # Eviction or a deadline may remove a key. It may never return a wrong value.
                        require(value is None or value == model.get(key), f"wrong value for {key!r}")
                    elif kind < 7:
                        value = rng.randbytes(rng.choice((0, 9, 100, 1000, 4000)))
                        lifetime = rng.choice(((), (), ("PX", rng.randrange(1, 3000))))
                        require(client.command("SET", key, value, *lifetime) == b"+OK\r\n", "SET failed")
                        model[key] = value
                    elif kind == 7:
                        integer(client.command("DEL", key))
                        model.pop(key, None)
                    elif kind == 8:
                        integer(client.command("INCR", b"%d:n" % i))
                        integer(client.command("PEXPIRE", key, rng.randrange(1, 5000), "LT"))
                    else:
                        depth = 16
                        client.send(encode(["INCRBY", b"%d:p" % i, 2]) * depth)
                        for _ in range(depth):
                            integer(client.reply())
                    done += 1
                client.close()
                return done

            watcher = ThreadPoolExecutor(1)
            observing = watcher.submit(observe)
            done = sum(together(clients, work))
            stop.set()
            observing.result(timeout=30)
            watcher.shutdown()
            info = running.info()
            require(info["ferrumdb_protocol_errors"] == "0", "unexpected protocol errors")
            require(info["ferrumdb_command_errors"] == "0", "unexpected command errors")
            require(int(info["evicted_keys"]) > 0 and int(info["expired_keys"]) > 0, "no pressure")
            # Growth after the first third would indicate a leak.
            early, late = samples[len(samples) // 3], samples[-1]
            require(late[0] < early[0] * 1.25 + 8, f"resident memory grew from {early[0]:.1f} to {late[0]:.1f} MiB")
            require(late[1] <= early[1] + 4, f"handles grew from {early[1]} to {late[1]}")
            keys = [b"%d:%d" % (i, k) for i in range(clients) for k in range(1500)]
            keys += [b"%d:%s" % (i, k) for i in range(clients) for k in (b"n", b"p")]

            def dump(target):
                client = target.client()
                found = {}
                for at in range(0, len(keys), 500):
                    part = keys[at:at + 500]
                    client.send(b"".join(encode(["PTTL", key]) for key in part))
                    # Only keys without a deadline must survive the restart unchanged.
                    kept = [key for key in part if integer(client.reply()) == -1]
                    if kept:
                        found.update(zip(kept, array(client.command("MGET", *kept))))
                client.close()
                return found

            before = dump(running)
            require(running.stop().startswith("Shutdown graceful"), "shutdown was not graceful")
            running = Server(engine, directory, *flags)
            after = dump(running)
            changed = [key for key in before.keys() | after.keys() if before.get(key) != after.get(key)]
            require(not changed, f"restart changed {len(changed)} of {len(before)} persistent keys: {changed[:5]}")
        finally:
            stop.set()
            running.close()
    return (f"{done:,} operations in {options.seconds} s, {info['evicted_keys']} evictions, "
            f"{info['expired_keys']} expirations, resident {early[0]:.1f} -> {late[0]:.1f} MiB, "
            f"handles {early[1]} -> {late[1]}, {len(before)} persistent keys equal after restart")


def running_compaction(running):
    client = running.client()
    reply = client.command("FERRUMDB.COMPACT")
    client.close()
    return reply == b"+OK\r\n"


def increments(engine, _):
    clients, each = 16, 2000
    with server(engine) as running:
        def work(i):
            client = running.client()
            client.send(encode(["INCR", "shared"]) * each)
            replies = [integer(client.reply()) for _ in range(each)]
            require(replies == sorted(replies), "replies out of order")
            client.close()
            return replies

        seen = [n for replies in together(clients, work) for n in replies]
        require(sorted(seen) == list(range(1, clients * each + 1)), "lost or repeated increment")
    return f"{clients * each:,} increments from {clients} clients, every result returned exactly once"


def conditional(engine, _):
    clients, rounds = 16, 200
    with server(engine) as running:
        def work(i):
            client = running.client()
            for n in range(rounds):
                client.send(encode(["SET", f"lock{n}", str(i), "NX", "EX", "100"]))
            won = [n for n in range(rounds) if client.reply() == b"+OK\r\n"]
            client.close()
            return won

        winners = together(clients, work)
        client = running.client()
        require(sorted(n for won in winners for n in won) == list(range(rounds)), "a lock had several winners or none")
        for i, won in enumerate(winners):
            for n in won:
                require(bulk(client.command("GET", f"lock{n}")) == str(i).encode(), "stored token is not the winner's")
        require(client.command("SET", "absent", "x", "XX") == b"$-1\r\n", "XX wrote a missing key")
        require(client.command("EXISTS", "absent") == b":0\r\n", "rejected write left a key")
        client.close()
    return f"{rounds} SET NX races between {clients} clients, exactly one winner each"


def large(engine, _):
    size = 16 * MIB
    values = [random.Random(SEED + i).randbytes(size) for i in range(3)]
    # By default glibc keeps up to about 150 MiB of freed blocks here, which would
    # hide a leak. With a fixed threshold it returns large blocks at once.
    with server(engine, "--max-clients", 8, env={"MALLOC_MMAP_THRESHOLD_": str(MIB)}) as running:
        def work(i):
            client = running.client()
            require(client.command("SET", f"big{i}", values[i]) == b"+OK\r\n", "large SET failed")
            require(bulk(client.command("GET", f"big{i}")) == values[i], "large value changed")
            require(client.command("APPEND", f"big{i}", "x") == b"-ERR string exceeds configured limit\r\n", "over limit")
            require(client.command("STRLEN", f"big{i}") == b":%d\r\n" % size, "failed APPEND changed the value")
            client.close()

        together(len(values), work)
        client = running.client()
        require(client.command("MGET", "big0", "big1") == b"-ERR response exceeds configured limit\r\n", "reply budget")
        # The header alone is refused, before any payload is sent or buffered.
        client.send(b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$%d\r\n" % (size + 1))
        require(client.reply()[:1] == b"-" and client.reply() is None, "oversized header accepted")
        client.close()
        client = running.client()
        require(client.command("DEL", "big0", "big1", "big2") == b":3\r\n", "cleanup")
        client.close()
        resident = settled(lambda: resources(running.process.pid)[0], lambda mib: mib < 32, "memory not returned")
    return f"three concurrent 16 MiB values intact, limits enforced, {resident:.1f} MiB resident after DEL"


def malformed(engine, _):
    rng, attempts = random.Random(SEED), 600
    valid = [encode(["SET", "k", b"\0\r\n"]), encode(["GET", "guard"]), encode(["MGET", "k", "x"]), encode(["PING"])]
    fixed = [b"\0", b"GET k\r\n", b"*-2\r\n", b"*99999999999999999999\r\n", b"*65537\r\n", b"$16777217\r\n",
             b"*1\r\n" * 80, b"*1\r\n$3\nGET\r\n", b"*1\r\n$4\r\nPINGxx", b":1\r\n", b"+OK\r\n", b"-ERR\r\n", b"$-1\r\n",
             b"*2\r\n$3\r\nGET\r\n*0\r\n", b"*1\r\n:9223372036854775808\r\n", b"+" + b"a" * 70000, b"*" + b"9" * 70000]
    with server(engine, "--max-clients", 8) as running:
        guard = running.client()
        guard.command("SET", "guard", "untouched")
        outcomes = {"error": 0, "closed": 0, "answered": 0}
        for n in range(attempts):
            if n < len(fixed):
                data = fixed[n]
            else:
                data = bytearray(b"".join(rng.choices(valid, k=rng.randrange(1, 4))))
                for _ in range(rng.randrange(1, 5)):
                    at, action = rng.randrange(len(data)), rng.randrange(3)
                    if action == 0:
                        data[at] = rng.choice(b"*$+-:\r\n0123456789\xff")
                    elif action == 1:
                        del data[at:at + rng.randrange(1, 6)]
                    else:
                        data[at:at] = rng.randbytes(rng.randrange(1, 6))
                    if not data:
                        data = bytearray(b"!")
                data = bytes(data)
            client = running.client()
            try:
                client.send(data)
                client.socket.shutdown(socket.SHUT_WR)
                replies = []
                while (reply := client.reply()) is not None:
                    replies.append(reply)
                outcomes["error" if any(r[:1] == b"-" for r in replies) else "answered" if replies else "closed"] += 1
            except OSError:
                outcomes["closed"] += 1  # reset while the server refused the rest
            finally:
                client.close()
        # Mutations can produce a valid write to another key. The guard key is only ever read.
        require(bulk(guard.command("GET", "guard")) == b"untouched", "malformed input changed data")
        settled(lambda: running.info("clients")["connected_clients"], lambda n: n == "2", "connections leaked")
        info = running.info("stats")
        require(int(info["ferrumdb_protocol_errors"]) > attempts // 3, "protocol errors were not counted")
        guard.close()
        require("panics=0" in running.stop(), "a worker panicked")
    return f"{attempts} hostile connections ({outcomes}), data intact, no panics"


def churn(engine, _):
    rounds, clients, limit = 100, 12, 16
    full = b"-ERR max number of clients reached\r\n"
    refused = [0] * clients
    with server(engine, "--max-clients", limit) as running:
        def cycle(count):
            def work(i):
                for n in range(count):
                    client = running.client()
                    if n % 3 == 0:
                        # Abandoned connections hold their slots until the server notices.
                        reply = client.command("PING")
                        refused[i] += reply != b"+PONG\r\n"
                        require(reply in (b"+PONG\r\n", full, None), f"unexpected {reply!r}")
                    elif n % 3 == 1:
                        client.send(b"*2\r\n$4\r\nECHO\r\n$100\r\nhalf")  # vanish mid-request
                    else:
                        client.send(encode(["INCR", "n"]) * 20)
                        # A zero linger time sends a reset with replies still unread.
                        client.socket.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER,
                                                 struct.pack("hh" if os.name == "nt" else "ii", 1, 0))
                    client.close()
            together(clients, work)
            settled(lambda: running.info("clients")["connected_clients"], lambda n: n == "1", "clients remain")

        cycle(rounds // 4)
        require(sum(refused) < clients * rounds // 12, "most connections were refused")
        time.sleep(0.3)
        before = resources(running.process.pid)
        cycle(rounds)
        time.sleep(0.3)
        after = resources(running.process.pid)
        require(after[1] <= before[1] + 4, f"handles grew from {before[1]} to {after[1]}")
        require(after[0] <= before[0] + 8, f"resident memory grew from {before[0]:.1f} to {after[0]:.1f} MiB")
        # Fill every slot, overflow, then confirm that the freed slots are usable.
        held = [running.client() for _ in range(limit)]
        for client in held:
            require(client.command("PING") == b"+PONG\r\n", "slot unusable")
        extra = running.client()
        require(extra.reply() in (full, None), "limit not enforced")
        extra.close()
        for client in held:
            client.close()
        settled(lambda: running.info("clients")["connected_clients"], lambda n: n == "1", "slots not returned")
        report = running.stop()
        require("panics=0" in report, report)
    total = clients * (rounds + rounds // 4)
    return f"{total:,} short connections, {sum(refused)} refused at the limit, handles {before[1]} -> {after[1]}, resident {before[0]:.1f} -> {after[0]:.1f} MiB"


def expiration(engine, _):
    keys, controls = 20_000, 100
    with server(engine, "--expiry-interval-ms", 20, "--expiry-batch-size", 512) as running:
        rng, client = random.Random(SEED), running.client()
        client.send(b"".join(encode(["SET", f"v{i}", "x", "PX", rng.randrange(400, 1200)]) for i in range(keys)))
        for _ in range(keys):
            require(client.reply() == b"+OK\r\n", "SET failed")
        for i in range(controls):
            client.command("SET", f"p{i}", "kept", *(("EX", 1000) if i % 2 else ()))
        began = time.monotonic()
        settled(lambda: integer(client.command("DBSIZE")), lambda n: n == controls, "due keys remain", 20)
        elapsed = time.monotonic() - began
        info = running.info("stats")
        require(info["ferrumdb_expiration_index_entries"] == str(controls // 2), "stale index entries")
        require(int(info["ferrumdb_active_expirations"]) >= keys * 9 // 10, "keys were not reclaimed by maintenance")
        require(client.command("EXISTS", *(f"p{i}" for i in range(controls))) == b":%d\r\n" % controls, "lost a live key")
        client.close()
    return f"{keys:,} unvisited keys reclaimed in {elapsed:.1f} s, {controls} live keys kept"


def eviction(engine, _):
    budget, clients, each, report = 256 * 1024, 6, 1500, []
    for policy in ("allkeys-lru", "allkeys-lfu", "volatile-ttl", "noeviction"):
        with server(engine, "--maxmemory", budget, "--maxmemory-policy", policy) as running:
            def work(i):
                rng, client, refused = random.Random(SEED + i), running.client(), 0
                for n in range(each):
                    lifetime = () if policy != "volatile-ttl" or n % 10 == 0 else ("EX", rng.randrange(100, 9000))
                    reply = client.command("SET", f"{i}:{n}", rng.randbytes(rng.randrange(400)), *lifetime)
                    refused += reply[:4] == b"-OOM"
                    require(reply == b"+OK\r\n" or reply[:4] == b"-OOM", f"unexpected {reply!r}")
                client.close()
                return refused

            refused = sum(together(clients, work))
            info = running.info()
            used, evicted = int(info["ferrumdb_accounted_memory_bytes"]), int(info["evicted_keys"])
            require(used <= budget and int(info["ferrumdb_peak_dataset_bytes"]) <= budget, "budget exceeded")
            require((evicted == 0) == (policy == "noeviction"), f"{policy} evicted {evicted}")
            require(refused == int(info["ferrumdb_memory_rejections"]), "rejections miscounted")
            require(refused == 0 if policy.startswith("allkeys") else True, "allkeys policy refused a write")
            require(refused > 0 if policy == "noeviction" else True, "noeviction accepted everything")
            report.append(f"{policy} {evicted}/{refused}")
    return "evicted/refused: " + ", ".join(report) + f", never above {budget:,} bytes"


def recovery(engine, options):
    """Kill the process during synchronous writes. No acknowledged write may be lost."""
    crashes, clients, acked = 4, 4, [0] * 4
    with tempfile.TemporaryDirectory(prefix="ferrumdb-reliability-") as directory:
        flags = ["--appendonly", "yes", "--aof-file", "kill.aof", "--appendfsync", "always",
                 "--aof-recovery", "truncate-tail"]
        for crash in range(crashes + 1):
            running = Server(engine, directory, *flags)
            try:
                client = running.client()
                for i in range(clients):
                    value = bulk(client.command("GET", f"n{i}"))
                    stored = int(value or 0)
                    # One request can be stored without its reply having arrived.
                    require(acked[i] <= stored <= acked[i] + 1, f"client {i} had {acked[i]}, recovered {stored}")
                    acked[i] = stored
                client.close()
                if crash == crashes:
                    break

                def work(i):
                    client = running.client()
                    try:
                        while (reply := client.command("INCR", f"n{i}")) is not None:
                            acked[i] = integer(reply)
                    except (OSError, ValueError):
                        pass
                    finally:
                        client.close()

                timer = threading.Timer(0.6 + crash * 0.13, running.process.kill)
                timer.start()
                together(clients, work)
                timer.join()
            finally:
                running.close()
    return f"{crashes} kills during {sum(acked):,} synchronous writes, none lost"


def refused(engine, directory, *flags):
    """Start a server that must reject its files, and return the message."""
    result = subprocess.run([str(binary()), "--port", "0", "--engine", engine, *map(str, flags)], cwd=directory,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=20,
                            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    require(result.returncode != 0 and "Server error" in result.stderr and "panicked" not in result.stderr,
            f"damaged input accepted or mishandled: {result}")
    return result.stderr


def corruption(engine, _):
    with tempfile.TemporaryDirectory(prefix="ferrumdb-reliability-") as directory:
        home = Path(directory)
        aof = ["--appendonly", "yes", "--aof-file", "data.aof"]
        running = Server(engine, directory, *aof, "--snapshot-file", "data.snap")
        client = running.client()
        for i in range(12):
            client.command("SET", f"k{i}", f"value {i}", *(("EX", 9000) if i % 3 == 0 else ()))
        client.command("MSET", "a", b"\0\xff", "b", "")
        require(client.command("SAVE") == b"+OK\r\n", "SAVE failed")
        client.close()
        running.stop()
        journal, snapshot = (home / "data.aof").read_bytes(), (home / "data.snap").read_bytes()
        rng = random.Random(SEED)
        flips = truncations = repaired = 0
        for name, content, flags in (("data.aof", journal, aof), ("data.snap", snapshot, ["--restore-snapshot", "data.snap"])):
            for at in sorted({0, 9, 10, 12, 16, len(content) - 1, *rng.sample(range(len(content)), 14)}):
                damaged = bytearray(content)
                damaged[at] ^= 1 << rng.randrange(8)
                (home / name).write_bytes(damaged)
                refused(engine, directory, *flags)
                require((home / name).read_bytes() == damaged, "a refused file was modified")
                flips += 1
            for size in sorted({0, 5, 11, len(content) - 1, *rng.sample(range(13, len(content)), 6)}):
                (home / name).write_bytes(content[:size])
                # The journal may end exactly between two records, which is complete.
                boundary = name == "data.aof" and size in frame_ends(content)
                if not boundary:
                    refused(engine, directory, *flags)
                    require((home / name).read_bytes() == content[:size], "a refused file was modified")
                truncations += 1
                if name == "data.aof" and size >= 12 and not boundary:
                    for stale in home.glob("*.tail-backup*"):
                        stale.unlink()
                    running = Server(engine, directory, *aof, "--aof-recovery", "truncate-tail")
                    try:
                        whole = [end for end in frame_ends(content) if end <= size]
                        client = running.client()
                        require(integer(client.command("DBSIZE")) == min(len(whole) - 1, 12), "wrong prefix recovered")
                        client.close()
                    finally:
                        running.close()
                    require((home / "data.aof.tail-backup").read_bytes() == content[:size], "backup differs")
                    repaired += 1
        for name, content in (("empty", b""), ("text", b"not a database\n" * 40), ("rdb", b"REDIS0011" + bytes(200))):
            (home / name).write_bytes(content)
            refused(engine, directory, "--appendonly", "yes", "--aof-file", name)
            refused(engine, directory, "--restore-snapshot", name)
        (home / "folder").mkdir()
        refused(engine, directory, "--appendonly", "yes", "--aof-file", "folder")
        refused(engine, directory, "--appendonly", "yes", "--aof-file", "absent/data.aof")
        shutil.copy(home / "data.snap", home / "swap")
        refused(engine, directory, "--appendonly", "yes", "--aof-file", "swap")
    return f"{flips} bit flips and {truncations} truncations detected, {repaired} tails repaired with exact backups"


def frame_ends(journal):
    ends, at = [12], 12
    while at < len(journal):
        at += int.from_bytes(journal[at:at + 4], "little") + 8
        ends.append(at)
    return ends


def shutdown(engine, _):
    """Shut down under load. Every acknowledged write must be on disk."""
    clients = 8
    with tempfile.TemporaryDirectory(prefix="ferrumdb-reliability-") as directory:
        flags = ["--appendonly", "yes", "--aof-file", "stop.aof", "--appendfsync", "no"]
        running = Server(engine, directory, *flags)
        acked, started = [0] * clients, threading.Event()
        try:
            def work(i):
                client = running.client()
                try:
                    while (reply := client.command("INCR", f"n{i}")) is not None:
                        acked[i] = integer(reply)
                        if acked[i] == 50:
                            started.set()
                except OSError:
                    pass
                finally:
                    client.close()

            silent = running.client()  # an idle connection must not delay shutdown
            with ThreadPoolExecutor(1) as pool:
                load = pool.submit(together, clients, work)
                require(started.wait(20), "no load")
                time.sleep(0.3)
                began = time.monotonic()
                report = running.stop()
                elapsed = time.monotonic() - began
                load.result(timeout=20)
            silent.close()
            require(report.startswith("Shutdown graceful") and "panics=0" in report, report)
            require(elapsed < 5, f"shutdown took {elapsed:.1f} s")
            running = Server(engine, directory, *flags)
            client = running.client()
            for i in range(clients):
                stored = int(bulk(client.command("GET", f"n{i}")))
                require(acked[i] <= stored <= acked[i] + 1, f"acknowledged {acked[i]}, recovered {stored}")
            client.close()
        finally:
            running.close()
    return f"stopped in {elapsed * 1000:.0f} ms under load, all {sum(acked):,} acknowledged writes recovered"


def signals(engine, _):
    """The operating system's stop requests drain the server like a typed shutdown."""
    windows = os.name == "nt"
    # Windows can deliver only Ctrl+Break to one process group. Ctrl+C takes the same path.
    names = ["CTRL_BREAK_EVENT"] if windows else ["SIGTERM", "SIGINT", "SIGHUP"]
    group = {"creationflags": subprocess.CREATE_NEW_PROCESS_GROUP} if windows else {}
    for name in names:
        with tempfile.TemporaryDirectory(prefix="ferrumdb-reliability-") as directory:
            flags = ["--port", "0", "--engine", engine, "--appendonly", "yes", "--aof-file", "signal.aof",
                     "--appendfsync", "no"]
            process = subprocess.Popen([str(binary()), *flags], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                       text=True, cwd=directory, **group)
            try:
                process.stdout.readline()
                client = Client(int(process.stdout.readline().rsplit(":", 1)[1]))
                require(client.command("SET", "kept", name) == b"+OK\r\n", "SET")
                process.send_signal(getattr(signal, name))  # the client is still connected
                status = process.wait(timeout=20)
                report = process.stdout.read()
                client.close()
            finally:
                process.kill()
                process.wait(timeout=10)
                process.stdout.close()
            require(status == 0 and report.startswith("Shutdown graceful"), f"{name}: exit {status}: {report}")
            running = Server(engine, directory, "--appendonly", "yes", "--aof-file", "signal.aof")
            try:
                client = running.client()
                require(bulk(client.command("GET", "kept")) == name.encode(), f"{name}: write lost")
                client.close()
            finally:
                running.close()
    return "graceful exit 0 and data kept after " + ", ".join(names)


def demos(engine, _):
    """The demonstration clients check their own replies and must keep working."""
    names = ("resp2_client", "database_client", "expiration", "concurrent_clients")
    with server(engine) as running:
        for name in names:
            script = ROOT / "examples" / f"{name}.py"
            done = subprocess.run([sys.executable, "-B", str(script), "--port", str(running.port)],
                                  capture_output=True, encoding="utf-8", timeout=60,
                                  env={**os.environ, "PYTHONIOENCODING": "utf-8"})
            require(done.returncode == 0, f"{name}: {done.stderr.strip()}")
        require(running.info("KEYSPACE") == {}, "a demonstration left keys behind")
    return "passed: " + ", ".join(names)


CHECKS = {check.__name__: check for check in (increments, conditional, large, malformed, churn, expiration,
                                              eviction, recovery, corruption, shutdown, signals, demos, mixed)}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--only", choices=CHECKS, action="append", help="repeatable, default all checks")
    parser.add_argument("--engine", choices=("mutex", "dedicated"), action="append")
    parser.add_argument("--seconds", type=int, default=20, help="length of the mixed workload per engine")
    options = parser.parse_args()
    if not 3 <= options.seconds <= 3600:
        parser.error("--seconds must be 3..=3600")
    for engine in options.engine or ("mutex", "dedicated"):
        for name in options.only or CHECKS:
            began = time.monotonic()
            result = CHECKS[name](engine, options)
            print(f"{engine:9} {name:11} {time.monotonic() - began:5.1f} s  {result}", flush=True)
    print("All requested reliability checks passed.")


if __name__ == "__main__":
    main()
