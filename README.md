# FerrumDB

FerrumDB is a Rust systems engineering project to build a high-performance, Redis-compatible, in-memory key-value database from scratch.

**Phase 2** implements a synchronous TCP echo server using only the Rust standard library. It listens on `127.0.0.1:6380` and echoes arbitrary bytes over one persistent connection at a time. RESP2, Redis commands, storage, and `redis-cli` compatibility are future work.

## Objectives

- Implement RESP2 directly and validate the supported Redis commands with `redis-cli`.
- Keep transport, protocol, command execution, and storage independently testable.
- Define expiration, eviction, and durability behavior before relying on each feature.
- Measure throughput and latency against Redis using reproducible workloads and comparable settings.

## Roadmap

- [x] Cargo project, version banner, and startup smoke test
- [x] Sequential TCP echo server and loopback integration tests
- [ ] Concurrent client connections with Tokio
- [ ] RESP2 parsing and encoding, plus Redis CLI compatibility
- [ ] In-memory key-value storage, Redis commands, and Redis data structures
- [ ] Per-key TTL and automatic expiration
- [ ] Configurable memory limits and LRU and LFU eviction policies
- [ ] Append-only file persistence, snapshots, and crash recovery
- [ ] Primary-replica replication
- [ ] Reproducible performance benchmarks against Redis
- [ ] CI/CD and Docker deployment

## Build and run

Use a stable Rust toolchain with Cargo that supports Rust 2024 (Rust 1.85 or newer). Run these commands from the repository root.

```sh
cargo build
cargo run
```

After a successful bind, the server displays these lines and waits for connections.

```text
FerrumDB v0.1.0
Listening on 127.0.0.1:6380
```

Press Ctrl+C to stop the server. If the port is occupied, startup fails with the address and the operating system's error. To print the version and exit without binding a socket, run `cargo run -- --version`.

## Try it on Windows

Leave `cargo run` running in the first PowerShell window. In a second window, run the following with Python 3 installed. Substitute `py -3` for `python` if you use the Windows Python launcher.

```powershell
@'
import socket

with socket.create_connection(("127.0.0.1", 6380), timeout=5) as client:
    for payload in (b"hello", b"\x00\xffFerrumDB"):
        client.sendall(payload)
        received = bytearray()
        while len(received) < len(payload):
            chunk = client.recv(len(payload) - len(received))
            if not chunk:
                raise EOFError("Server closed before the echo was complete")
            received.extend(chunk)
        assert received == payload
        print("Echo verified", bytes(received))
'@ | python -
```

Expect two `Echo verified` lines. Run the snippet again to test a new connection. TCP carries an ordered stream of bytes, so a single `recv` may return only part of what was sent. The client uses the known payload length to decide when each echo is complete.

## Development checks

Install `rustfmt` and Clippy with `rustup component add rustfmt clippy` if your toolchain is missing them.

```sh
cargo fmt --check
cargo check
cargo clippy --all-targets -- -D warnings
cargo test
```

The networking tests bind to `127.0.0.1:0` so the OS assigns a free port to each test. You can run them while the server is listening on port 6380.

## Current limitations

An idle client or a client that stops reading echoes can block every queued client. This sequential design keeps socket behavior observable while the project establishes binary-safe reads, writes, and disconnect handling. The [architecture notes](docs/architecture.md) describe the connection lifecycle and the planned transition to RESP2 and Tokio.
