"""Exercise bounded loopback admission and local shutdown. Standard library only."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
import queue
import select
import socket
import subprocess
import sys
import threading
import time

from database_client import read_reply
from resp2_client import request

ROOT = Path(__file__).resolve().parents[1]
TIMEOUT = 8
REJECTION = b"-ERR max number of clients reached\r\n"


def require(condition, message):
    if not condition:
        raise AssertionError(message)


class Client:
    def __init__(self, addr):
        self.socket = socket.create_connection(addr, timeout=TIMEOUT)
        self.reader = self.socket.makefile("rb")

    def call(self, *parts):
        self.socket.sendall(request(*parts))
        return read_reply(self.reader)

    def ping(self):
        reply = self.call(b"PING")
        require(reply == "+PONG", f"unexpected PING response {reply!r}")
        return reply

    def info(self, show=False):
        data = self.call(b"INFO", b"CLIENTS").decode("ascii")
        if show:
            print(data.rstrip())
        return {k: int(v) for k, v in (line.split(":") for line in data.splitlines()[1:])}

    def finish(self):
        self.socket.shutdown(socket.SHUT_WR)
        require(self.reader.read(1) == b"", "expected EOF")
        self.close()

    def close(self):
        self.reader.close()
        self.socket.close()


@contextmanager
def server(engine, limit, idle):
    target = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target"))
    binary = target / "release" / ("ferrumdb.exe" if os.name == "nt" else "ferrumdb")
    options = ["--engine", engine, "--max-clients", str(limit), "--idle-timeout", str(idle),
               "--interactive", "--port", "0"]
    if engine == "dedicated":
        options += ["--queue-capacity", "1"]
    with subprocess.Popen([binary, *options], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0)) as child:
        lines = queue.Queue()

        def startup():
            for _ in range(2):
                lines.put(child.stdout.readline().strip())

        reader = threading.Thread(target=startup, daemon=True)
        reader.start()
        try:
            banner = lines.get(timeout=TIMEOUT)
            address = lines.get(timeout=TIMEOUT)
            reader.join(timeout=TIMEOUT)
            require(banner.startswith("FerrumDB v") and address.startswith("Listening on 127.0.0.1:"),
                    f"startup failed {banner} {address}")
            addr = ("127.0.0.1", int(address.rsplit(":", 1)[1]))
            print(f"{engine} | {banner} | {address}")
            yield addr, child
            print("stdin -> shutdown")
            child.stdin.write("shutdown\n")
            child.stdin.flush()
            code = child.wait(timeout=TIMEOUT)
            outcome = child.stdout.readline().strip()
            print(outcome)
            require(code == 0 and outcome.startswith("Shutdown graceful "), "shutdown failed")
            stats = {k: int(v) for k, v in (p.split("=") for p in outcome.split()[2:])}
            require(stats["active"] == stats["forced"] == stats["panics"] == stats["spawn_failures"] == 0
                    and stats["admitted"] == stats["closed"] == stats["joined"]
                    and stats["peak"] == limit, "final accounting mismatch")
            if idle:
                require(stats["idle"] == 1 and stats["rejected"] == 1, "demo counters")
            else:
                require(stats["admitted"] == 129 and stats["rejected"] == 128, "wave counters")
            with socket.socket() as probe:
                if os.name != "nt":
                    probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                probe.bind(addr)
                probe.listen()
            print(f"exit={code} port={addr[1]} rebound successfully")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait(timeout=TIMEOUT)
            reader.join(timeout=TIMEOUT)


def demo(engine):
    with ExitStack() as clients:
        with server(engine, 3, 1) as (addr, _):
            def connect():
                c = Client(addr)
                clients.callback(c.close)
                return c

            a, b, c = connect(), connect(), connect()
            print("First three ->", a.ping(), b.ping(), c.ping())
            fourth = connect()
            error = fourth.reader.readline(128)
            print("Fourth ->", repr(error))
            require(error == REJECTION and not fourth.reader.read(1), "expected rejection and EOF")
            c.finish()
            replacement = connect()
            print("Replacement ->", replacement.ping())
            info = a.info(show=True)
            require(info["connected_clients"] == 3 and info["ferrumdb_rejected_connections"] == 1,
                    "wrong admission counts")
            # Keep two clients active until the other actually reaches EOF.
            deadline = time.monotonic() + TIMEOUT
            while not select.select([b.socket], [], [], .2)[0]:
                require(time.monotonic() < deadline, "idle deadline exceeded")
                a.ping()
                replacement.ping()
            require(not b.reader.read(1), "expected idle EOF")
            info = a.info()
            require(info["connected_clients"] == 2 and info["ferrumdb_idle_disconnects"] == 1,
                    "idle accounting mismatch")
            print("Idle EOF -> active=2 idle_disconnects=1")


def stress(engine):
    sys.path.insert(0, str(ROOT / "benchmarks"))
    from process_sample import snapshot

    with server(engine, 16, 0) as (addr, child):
        def threads():
            return snapshot([child.pid]).get(child.pid, (None, None))[1]

        baseline = threads()
        observed = []
        with ThreadPoolExecutor(max_workers=32) as pool:
            for wave in range(8):
                gate = threading.Barrier(32, timeout=TIMEOUT)

                def connect():
                    gate.wait()
                    return Client(addr)

                with ExitStack() as cleanup:
                    live = {}
                    for client in pool.map(lambda _: connect(), range(32), timeout=TIMEOUT*2):
                        cleanup.callback(client.close)
                        live[client.socket] = client
                    # Rejected peers receive unsolicited errors. Leave the admitted
                    # sockets quiet until every excess connection is accounted for.
                    deadline = time.monotonic() + TIMEOUT
                    while len(live) > 16:
                        ready = select.select(list(live), [], [], max(0, deadline-time.monotonic()))[0]
                        require(ready, "waiting for rejections timed out")
                        for sock in ready:
                            rejected = live.pop(sock)
                            require(rejected.reader.readline(128) == REJECTION, "bad rejection")
                            require(not rejected.reader.read(1), "rejected socket stayed open")
                    require(len(live) == 16, "incorrect admission count")
                    for client in live.values():
                        client.ping()
                    stats = next(iter(live.values())).info()
                    require(stats["connected_clients"] == stats["ferrumdb_peak_clients"] == 16
                            and stats["ferrumdb_rejected_connections"] == (wave+1)*16
                            and stats["ferrumdb_closed_connections"] == wave*16, "wave accounting")
                    for client in live.values():
                        client.finish()
                if baseline is not None:
                    deadline = time.monotonic() + TIMEOUT
                    while (current := threads()) > baseline+1:
                        require(time.monotonic() < deadline, "workers failed to return to baseline")
                        time.sleep(.01)
                    observed.append(current)
        print("8 waves x 32 -> admitted=128 rejected=128 peak=16")
        print(f"Process threads baseline={baseline} after waves={observed}")
        final = Client(addr)
        try:
            print("Post-churn PING ->", final.ping())
            counts = final.info()
            require(counts["connected_clients"] == 1 and counts["ferrumdb_closed_connections"] == 128,
                    "permits leaked")
        finally:
            final.finish()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--stress", action="store_true")
    args = parser.parse_args()
    for selected in ("mutex", "dedicated"):
        (stress if args.stress else demo)(selected)
