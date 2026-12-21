"""Check shared FerrumDB state with simultaneous standard-library RESP2 clients."""

import argparse
import socket
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier
from uuid import uuid4

from database_client import read_reply, show_info
from resp2_client import request

TIMEOUT = 10


def call(sock, reader, *parts):
    sock.sendall(request(*parts))
    result = read_reply(reader)
    if isinstance(result, str) and result.startswith("-"):
        raise ValueError(f"{parts[0]!r} failed with {result}")
    return result


def verify(actual, expected):
    if actual != expected:
        raise ValueError(f"Expected {expected!r}, received {actual!r}")


def run(address, clients, operations):
    prefix = b"ferrumdb:concurrent:" + uuid4().hex.encode("ascii") + b":"
    name, counter, winner = (prefix + key for key in (b"name", b"counter", b"winner"))
    labels = [f"client-{i}".encode("ascii") for i in range(clients)]
    private = [prefix + label for label in labels]
    keys = [name, counter, winner, *private]
    ready = Barrier(clients, timeout=TIMEOUT)

    def worker(i):
        with socket.create_connection(address, timeout=TIMEOUT) as sock, sock.makefile("rb") as reader:
            verify(call(sock, reader, b"PING"), "+PONG")
            verify(call(sock, reader, b"GET", name), b"sarthak")
            ready.wait()
            won = call(sock, reader, b"SET", winner, labels[i], b"NX")
            if won not in ("+OK", None):
                raise ValueError(f"Unexpected SET NX result {won!r}")
            verify(call(sock, reader, b"SET", private[i], labels[i]), "+OK")
            verify(call(sock, reader, b"GET", private[i]), labels[i])
            values = [call(sock, reader, b"INCR", counter) for _ in range(operations)]
            return won, values

    with socket.create_connection(address, timeout=TIMEOUT) as control, control.makefile("rb") as reader:
        verify(call(control, reader, b"EXISTS", *keys), 0)
        try:
            verify(call(control, reader, b"SET", name, b"sarthak"), "+OK")
            verify(call(control, reader, b"SET", counter, b"0"), "+OK")
            with ThreadPoolExecutor(max_workers=clients) as pool:
                results = list(pool.map(worker, range(clients)))
            print(f"{len(results)} live workers verified PING and shared GET = sarthak")
            winners = [labels[i] for i, (won, _) in enumerate(results) if won == "+OK"]
            verify(len(winners), 1)
            stored = call(control, reader, b"GET", winner)
            verify(stored, winners[0])
            print(f"SET NX winner = {stored!r}, {clients - len(winners)} rejected")
            independent = call(control, reader, b"MGET", *private)
            verify(independent, labels)
            print(f"Verified {len(independent)} independent keys")
            increments = sorted(n for _, values in results for n in values)
            total = clients * operations
            if increments != list(range(1, total + 1)):
                raise ValueError("Missing, duplicate or incorrect INCR replies")
            final = call(control, reader, b"GET", counter)
            verify(final, str(total).encode("ascii"))
            print(f"INCR {clients} x {operations}, replies 1..{len(increments)} once each, final {int(final)}")
            show_info(control, reader, "INFO STATS after workload", b"STATS")
        finally:
            removed = call(control, reader, b"DEL", *keys)
            remaining = call(control, reader, b"EXISTS", *keys)
            print(f"Removed {removed} demo keys, {remaining} remaining")
            verify(remaining, 0)
        verify(removed, len(keys))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--clients", type=int, default=10)
    parser.add_argument("--operations", type=int, default=100, help="increments per worker")
    parser.add_argument("--port", type=int, default=6380)
    args = parser.parse_args()
    if args.clients < 1 or args.operations < 1 or not 1 <= args.port <= 65535:
        parser.error("Use positive client and operation counts and a port in 1..65535")
    run(("127.0.0.1", args.port), args.clients, args.operations)
