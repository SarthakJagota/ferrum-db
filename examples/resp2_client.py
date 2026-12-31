"""Check the running FerrumDB server using only Python's standard library."""

import argparse
import socket
import sys


def request(*parts):
    """Build an array of bulk strings. All lengths count bytes."""
    wire = bytearray(f"*{len(parts)}\r\n", "ascii")
    for part in parts:
        wire.extend(f"${len(part)}\r\n".encode("ascii"))
        wire.extend(part)
        wire.extend(b"\r\n")
    return wire


def check_reply(client, expected):
    received = bytearray()
    while len(received) < len(expected):
        chunk = client.recv(len(expected) - len(received))
        if not chunk:
            raise EOFError(f"expected {expected!r}, connection ended after {bytes(received)!r}")
        received.extend(chunk)
    if received != expected:
        raise ValueError(f"expected {expected!r}, received {bytes(received)!r}")
    print(f"Verified {expected!r}")


def main(port):
    with socket.create_connection(("127.0.0.1", port), timeout=5) as client:
        client.sendall(request(b"PING"))
        check_reply(client, b"+PONG\r\n")

        client.sendall(request(b"ECHO", b"FerrumDB"))
        check_reply(client, b"$8\r\nFerrumDB\r\n")

        # Pipeline two more commands before reading either response.
        client.sendall(request(b"PING", b"hello") + request(b"ECHO", b"\x00\xff\r\n"))
        client.shutdown(socket.SHUT_WR)
        check_reply(client, b"$5\r\nhello\r\n")
        check_reply(client, b"$4\r\n\x00\xff\r\n\r\n")
        if client.recv(1):
            raise ValueError("unexpected bytes after the last reply")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, default=6380)
    port = parser.parse_args().port
    try:
        main(port)
    except (OSError, EOFError, ValueError) as error:
        sys.exit(f"FerrumDB check failed: {error}")
