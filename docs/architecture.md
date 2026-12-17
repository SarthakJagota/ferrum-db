# FerrumDB architecture

## Phase 2 implementation

FerrumDB currently echoes TCP bytes using blocking standard-library I/O. Run `cargo run` to start the server on `127.0.0.1:6380`. The [Windows example](../README.md#try-it-on-windows) exercises two exchanges over a single connection.

| File | Responsibility |
| --- | --- |
| `src/main.rs` | Parse the optional `--version` flag, print the banner, start the server, and report startup or listener failures through the process exit code. |
| `src/lib.rs` | Expose the server module to the binary and integration tests. |
| `src/server.rs` | Bind a listener, handle connections sequentially, and isolate each client's echo loop. |
| `tests/startup.rs` | Run the executable with `--version` and check its output and exit status. |
| `tests/tcp_server.rs` | Exercise production networking on ephemeral loopback ports, including binary transfers, disconnects, and errors. |

### Connection lifecycle

1. The version flag exits before binding. During normal startup, the server binds the loopback address and announces it only after success. Bind errors include the address and OS diagnostic.
2. The listener's incoming iterator blocks until a connection arrives. The server owns the accepted `TcpStream` and lends it mutably to the private echo handler.
3. The handler allocates one 4096-byte buffer per connection. For each positive read count, it passes exactly `&buffer[..count]` to `write_all`. That call handles short writes. No text decoding occurs.
4. An interrupted read is retried. A zero-byte read signals EOF, including when a client closes just its write side. The handler returns and Rust drops the stream, closing the server's socket. A reset or broken pipe ends only that client's turn and produces a client diagnostic.
5. The server resumes accepting. Interrupted accepts and connections dropped while queued are skipped. Other listener errors propagate to the entry point, which exits with failure.

TCP preserves byte order but carries no application message boundaries. A write can span several reads, and a read can include bytes from several writes. The echo handler can forward each chunk immediately. A future RESP2 decoder will retain incomplete frames and consume multiple complete frames from a single buffer.

### Sequential execution and testing

Blocking I/O lets this phase establish the socket lifecycle without a scheduler or shared state. An idle peer can hold the read indefinitely, and a slow reader can block a write. Other clients may complete a TCP handshake and wait in the OS queue until the current stream closes. Production sockets have no idle timeout or graceful shutdown command.

The binary passes the listener's incoming iterator to `serve`. Tests limit the same iterator to the number of connected clients and set socket timeouts on both ends. Scoped test threads join before the test returns. The large transfer test reads while writing to prevent both peers from waiting on full buffers.

## Planned request flow

1. The server reads TCP bytes into a per-connection buffer and passes the available bytes to the RESP2 decoder.
2. The decoder distinguishes a complete frame, incomplete input, and malformed input. Incomplete input stays buffered for the next read. Bulk strings remain bytes so keys and values can contain arbitrary binary data.
3. The command layer validates the command name and arguments, then invokes operations on the store. It decides command semantics and produces a logical reply.
4. The server maps the reply to a RESP2 frame, encodes it, and writes it to the client. Pipelined replies preserve request order on each connection.

## Planned responsibilities

| Component | Responsibility |
| --- | --- |
| Entry point | Wire together configuration and runtime components as they are introduced. |
| Server | Bind the TCP listener, manage connection lifecycles, buffer input, and write replies. Introduce Tokio when asynchronous socket I/O and concurrent connections are needed. |
| Protocol | Decode and encode RESP2 frames. Test framing with raw byte sequences, including partial reads and multiple frames in one buffer. |
| Commands | Validate names, arity, and argument types. Execute Redis command semantics through the store API and produce transport-independent replies. |
| Storage | Own keys, typed values, and metadata. Enforce expiration at access time and support bounded background cleanup. Account for memory and apply the configured eviction policy. |
| Persistence | Record ordered mutations in an append-only file, save consistent snapshots, and restore state from snapshots and logs. Define when writes are acknowledged and how recovery handles a partial log tail. |
| Replication | Stream a consistent initial state to replicas and apply subsequent mutations in primary order. Define how a replica catches up after reconnecting. |
| Configuration | Parse and validate settings such as the listen address, memory limit, eviction policy, and persistence paths when those features are introduced. |

## Future ownership and concurrency

When Tokio is introduced, each connection task will own its socket and receive buffer. Async reads and writes will allow other tasks to progress while a client waits. The RESP2 decoder can borrow bytes while inspecting a frame. The store will own any keys and values that survive the request, so it can keep them after the connection buffer is reused or dropped.

Start with one shared store when concurrent clients are introduced. A short, synchronous critical section can make one command's state changes atomic. Release the lock before awaiting socket or disk I/O so a slow connection cannot hold up other clients. Track mutation order when persistence or replication needs it. Consider sharding only if benchmarks identify the shared store as a bottleneck.

## Proposed directory structure

```text
ferrumdb/
├── src/
│   ├── main.rs
│   ├── lib.rs
│   ├── config.rs
│   ├── server/
│   ├── protocol/
│   ├── commands/
│   ├── storage/
│   ├── persistence/
│   └── replication/
├── tests/
│   ├── startup.rs
│   └── tcp_server.rs
├── benches/
├── docs/
│   └── architecture.md
├── .gitignore
├── Cargo.lock
├── Cargo.toml
└── README.md
```

Keep `server.rs` as a single file until it needs submodules. Add other modules as their features arrive. Keep focused unit tests near their implementations and use `tests/` for checks that exercise the executable or multiple components. Add `benches/` when there is a workload to measure.
