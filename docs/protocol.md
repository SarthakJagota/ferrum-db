# RESP2 protocol

FerrumDB speaks [RESP2](https://redis.io/docs/latest/develop/reference/protocol-spec/) with its own encoder and decoders. A request is a nonempty array of bulk strings. Replies keep request order, so clients can pipeline.

- A valid frame with a command error gets an `-ERR` reply, and the connection stays open.
- A malformed, oversized or truncated frame ends the connection after a best-effort error. An incomplete command never runs.
- Inline commands and RESP3 are not supported. [All differences](compatibility.md#comparison-with-real-redis-servers)

The server uses the incremental decoder, one per connection. The same types are available as a Rust library:

## Encode a RESP2 frame

Use `ferrumdb::protocol` to append a frame to a reusable byte buffer. This example encodes a two-element array.

```rust
use ferrumdb::protocol::{Frame, encode};

fn main() -> std::io::Result<()> {
    let frame = Frame::Array(vec![
        Frame::BulkString(b"ECHO".to_vec()),
        Frame::BulkString(b"hello".to_vec()),
    ]);
    let mut output = Vec::new();
    encode(&frame, &mut output)?;
    assert_eq!(output, b"*2\r\n$4\r\nECHO\r\n$5\r\nhello\r\n");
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

The encoder rejects CR or LF in simple strings and error messages, and limits nesting to 64 arrays per path. Invalid input leaves the destination intact. See the [encoding design](architecture.md#phase-3a-resp2-encoding) for error handling and depth rules.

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

Both decoders enforce the same six limits. The incremental decoder holds a partial value and a stack of unfinished arrays, moving completed children into their parents. Over N new bytes, parsing takes amortized O(N) work, even with one-byte fragments. Memory includes owned payloads, child vectors and the bounded stack. See the [state machine and allocation details](architecture.md#phase-3c-incremental-resp2-decoding).

## Fragmented-array experiment

Run `cargo run --release --example fragmented_array` to compare the two library APIs. On a local Windows 11 laptop with an i5-12450H, the median for 2,000 integers in 16-byte chunks was 16,462.72 µs for growing stateless prefixes and 50.66 µs for incremental feeds. The [full results and methodology](architecture.md#fragmented-array-experiment) cover four input sizes. The experiment measures in-memory parsing only.
