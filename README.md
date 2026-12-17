# FerrumDB

FerrumDB is a Rust systems engineering project to build a high-performance, Redis-compatible, in-memory key-value database from scratch.

**Phase 3A** adds a standalone RESP2 frame model and encoder using only the Rust standard library. The encoder is independent of TCP. The executable still echoes raw bytes on `127.0.0.1:6380`, one persistent connection at a time. RESP2 decoding, command execution, storage, and `redis-cli` compatibility are future work.

## Objectives

- Implement RESP2 directly and validate the supported Redis commands with `redis-cli`.
- Keep transport, protocol, command execution, and storage independently testable.
- Define expiration, eviction, and durability behavior before relying on each feature.
- Measure throughput and latency against Redis using reproducible workloads and comparable settings.

## Roadmap

- [x] Cargo project, version banner, and startup smoke test
- [x] Sequential TCP echo server and loopback integration tests
- [x] RESP2 frame types and binary-safe encoding
- [ ] RESP2 decoding and TCP integration
- [ ] Concurrent client connections with Tokio
- [ ] Redis CLI compatibility
- [ ] In-memory key-value storage, Redis commands, and Redis data structures
- [ ] Per-key TTL and automatic expiration
- [ ] Configurable memory limits and LRU and LFU eviction policies
- [ ] Append-only file persistence, snapshots, and crash recovery
- [ ] Primary-replica replication
- [ ] Reproducible performance benchmarks against Redis
- [ ] CI/CD and Docker deployment

## Encode a RESP2 frame

Use `ferrumdb::protocol` to append a frame to a reusable byte buffer. This example encodes a two-element array.

```rust
use ferrumdb::protocol::{Frame, encode};

fn main() -> std::io::Result<()> {
    let frame = Frame::Array(vec![
        Frame::BulkString(b"GET".to_vec()),
        Frame::BulkString(b"key".to_vec()),
    ]);
    let mut output = Vec::new();
    encode(&frame, &mut output)?;
    assert_eq!(output, b"*2\r\n$3\r\nGET\r\n$3\r\nkey\r\n");
    Ok(())
}
```

The table shows wire bytes with escaped carriage returns and line feeds. The format follows the [Redis protocol specification](https://redis.io/docs/latest/develop/reference/protocol-spec/).

| Frame | Example wire bytes |
| --- | --- |
| `SimpleString(String)` | `+OK\r\n` |
| `Error(String)` | `-ERR unknown command\r\n` |
| `Integer(i64)` | `:-42\r\n` |
| `BulkString(Vec<u8>)` | `$5\r\nhello\r\n` or empty `$0\r\n\r\n` |
| `NullBulkString` | `$-1\r\n` |
| `Array(Vec<Frame>)` | `*1\r\n:7\r\n` or empty `*0\r\n` |
| `NullArray` | `*-1\r\n` |

Bulk lengths count bytes, including embedded CRLF, zero bytes, and invalid UTF-8. Array lengths count immediate elements. Empty values have length zero. Null values use a length of `-1` and carry no payload.

The encoder rejects CR or LF in simple strings and error messages, and limits nesting to 64 arrays per path. Invalid input leaves the destination intact. See the [encoding design](docs/architecture.md#phase-3a-resp2-encoding) for error handling and depth rules.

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

Run `cargo test --test resp2_encoder` to check the encoder in isolation. The networking tests bind to `127.0.0.1:0` so the OS assigns a free port to each test. You can run them while the server is listening on port 6380.

## Current limitations

An idle client or a client that stops reading echoes can block every queued client. Encoding requires an entire frame in memory. A future decoder will read buffered bytes into frames before the server can process RESP2 requests. The [architecture notes](docs/architecture.md) describe the planned integration and migration to Tokio.
