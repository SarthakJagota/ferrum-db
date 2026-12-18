# FerrumDB

FerrumDB is a Rust systems engineering project to build a high-performance, Redis-compatible, in-memory key-value database from scratch.

**Phase 3D** tests the RESP2 encoder and both decoders with reproducible, generated inputs. The protocol library uses only the Rust standard library. The executable still echoes raw bytes on `127.0.0.1:6380`, one persistent connection at a time. TCP protocol integration, commands, storage, and `redis-cli` compatibility are future work.

## Objectives

- Implement RESP2 directly and validate the supported Redis commands with `redis-cli`.
- Keep transport, protocol, command execution, and storage independently testable.
- Define expiration, eviction, and durability behavior before relying on each feature.
- Measure throughput and latency against Redis using reproducible workloads and comparable settings.

## Roadmap

- [x] Cargo project, version banner, and startup smoke test
- [x] Sequential TCP echo server and loopback integration tests
- [x] RESP2 frame types and binary-safe encoding
- [x] Stateless RESP2 decoding with size, depth, and node limits
- [x] Incremental RESP2 decoding across fragmented reads
- [x] Bounded property and differential testing of the protocol library
- [ ] TCP protocol integration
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

## Decode a RESP2 frame

`decode(input: &[u8]) -> Result<Option<(Frame, usize)>, ProtocolError>` reads one value from an immutable slice. Use the byte count to advance through a pipeline.

```rust
use ferrumdb::protocol::{Frame, ProtocolError, decode};

fn main() -> Result<(), ProtocolError> {
    let input = b"+OK\r\n:42\r\n$5\r\nhel";
    let mut remaining = &input[..];
    while let Some((frame, consumed)) = decode(remaining)? {
        println!("{frame:?}");
        remaining = &remaining[consumed..];
    }
    assert_eq!(remaining, b"$5\r\nhel");
    assert_eq!(decode(b"$5\r\nhello\r\n")?, Some((Frame::BulkString(b"hello".to_vec()), 11)));
    Ok(())
}
```

| Result | Caller action |
| --- | --- |
| `Ok(Some((frame, consumed)))` | Use the owned value and advance exactly `consumed` bytes. |
| `Ok(None)` | Keep the entire undecoded suffix, append more bytes, and retry. |
| `Err(error)` | Handle malformed input or a limit violation. Retrying the same prefix cannot repair it. |

Simple strings and errors require valid UTF-8 because they use Rust `String`. Bulk strings preserve arbitrary bytes. FerrumDB limits each decoded frame to 32 MiB, each bulk payload to 16 MiB, each line to 64 KiB of content, each array to 65,536 elements, and the entire tree to 100,000 nodes and 64 array levels. The first frame's budget excludes trailing pipeline bytes.

Each stateless call borrows input and allocates owned values as they complete. Resubmitting a growing prefix repeats earlier work and can become quadratic across calls.

## Decode fragmented input

Create one `IncrementalDecoder` per stream. Feed it only new bytes. Each successful call returns the number of bytes consumed from that slice and at most one frame. The caller owns any remaining suffix.

```rust
use ferrumdb::protocol::{Frame, IncrementalDecoder, ProtocolError};

fn main() -> Result<(), ProtocolError> {
    let mut decoder = IncrementalDecoder::new();
    assert_eq!(decoder.feed(b"$5\r\nhel")?, (7, None));

    let tail = b"lo\r\n+OK\r\n";
    let (used, frame) = decoder.feed(tail)?;
    assert_eq!(used, 4);
    assert_eq!(frame, Some(Frame::BulkString(b"hello".to_vec())));
    assert_eq!(decoder.feed(&tail[used..])?, (5, Some(Frame::SimpleString("OK".into()))));
    assert!(decoder.is_idle());
    decoder.finish()
}
```

An empty slice returns `(0, None)` on a healthy decoder. Call `finish()` at EOF. It succeeds at a frame boundary and reports `TruncatedFrame` for incomplete input. After any error, further calls return `DecoderFailed` until `reset()` drops partial data and starts a fresh stream. A caller must establish a valid restart boundary or close the connection.

Both decoders enforce the same six limits. The incremental decoder holds a partial value and a stack of unfinished arrays, moving completed children into their parents. Over N new bytes, parsing takes amortized O(N) work, even with one-byte fragments. Memory includes owned payloads, child vectors and the bounded stack. See the [state machine and allocation details](docs/architecture.md#phase-3c-incremental-resp2-decoding).

### Fragmented-array experiment

Run `cargo run --release --example fragmented_array` to compare the two library APIs. On a local Windows 11 laptop with an i5-12450H, the median for 2,000 integers in 16-byte chunks was 16,462.72 µs for growing stateless prefixes and 50.66 µs for incremental feeds. The [full results and methodology](docs/architecture.md#fragmented-array-experiment) cover four input sizes. The experiment measures in-memory parsing only.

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

Run `cargo test --lib --test resp2_decoder --test resp2_incremental` for decoder checks or `cargo test --test resp2_encoder` for the encoder. Networking tests bind to `127.0.0.1:0` so the OS assigns a free port to each test. You can run them while the server is listening on port 6380.

### Generated protocol tests

`cargo test --test resp2_properties` runs seven in-memory properties with 256 cases each. The default seed is `314159`. The test-only `proptest` dependency generates bounded frame trees, binary payloads, uneven fragments and pipelines. Existing unit and integration tests cover exact wire examples, malformed input, state transitions and full protocol limits. See the [testing strategy](docs/architecture.md#phase-3d-protocol-testing) for the generator bounds and checks.

The first command in each example selects one property. The extended run uses 2,000 cases per property and a second seed. To replay a failure, use the same seed, case count, property name and locked versions.

**Git Bash**

```bash
cargo test --test resp2_properties fragmentation_independence -- --exact
PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000 cargo test --release --test resp2_properties
```

**PowerShell**

```powershell
cargo test --test resp2_properties fragmentation_independence -- --exact
$env:PROPTEST_RNG_SEED = '271828'
$env:PROPTEST_CASES = '2000'
cargo test --release --test resp2_properties
Remove-Item Env:PROPTEST_RNG_SEED, Env:PROPTEST_CASES
```

On failure, proptest tries smaller inputs and prints the minimized example. Keep useful seeds in `tests/resp2_properties.proptest-regressions`. Cargo reruns them with the property suite. Add a small deterministic regression test for a confirmed bug so the example survives generator changes.

## Current limitations

An idle client or a client that stops reading echoes can block every queued client. The incremental decoder returns a value only after the entire frame has arrived. The [architecture notes](docs/architecture.md) describe planned connection handling and migration to Tokio.
