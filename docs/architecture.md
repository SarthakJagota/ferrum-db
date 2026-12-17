# FerrumDB architecture

FerrumDB will separate socket I/O, RESP2 framing, command execution, and state management. Phase 1 contains the executable entry point and a smoke test. The structure below describes where future code belongs as each feature is implemented.

## Request flow

1. The server reads TCP bytes into a per-connection buffer and passes the available bytes to the RESP2 decoder.
2. The decoder distinguishes a complete frame, incomplete input, and malformed input. Incomplete input stays buffered for the next read. Bulk strings remain bytes so keys and values can contain arbitrary binary data.
3. The command layer validates the command name and arguments, then invokes operations on the store. It decides command semantics and produces a logical reply.
4. The server maps the reply to a RESP2 frame, encodes it, and writes it to the client. Pipelined replies preserve request order on each connection.

## Responsibilities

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

## Ownership and concurrency

Each connection task owns its socket and receive buffer. The decoder can borrow bytes while inspecting a frame. The store owns any keys and values that survive the request, so it can keep them after the connection buffer is reused or dropped.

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
│   └── startup.rs
├── benches/
├── docs/
│   └── architecture.md
├── .gitignore
├── Cargo.lock
├── Cargo.toml
└── README.md
```

Add `lib.rs` when integration tests or benchmarks need to exercise server components without launching the executable. Start with a single Rust file for a component if it fits there and move it into a directory as it grows. Keep focused unit tests near their implementations and use `tests/` for checks that exercise the executable or multiple components. Add `benches/` when there is a workload to measure.
