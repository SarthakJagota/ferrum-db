# FerrumDB

FerrumDB is a Rust systems engineering project to build a high-performance, Redis-compatible, in-memory key-value database from scratch. Phase 1 establishes a dependency-free Cargo project and a tested executable that prints `FerrumDB v0.1.0`.

## Objectives

- Implement RESP2 directly and validate the supported Redis commands with `redis-cli`.
- Keep transport, protocol, command execution, and storage independently testable.
- Define expiration, eviction, and durability behavior before relying on each feature.
- Measure throughput and latency against Redis using reproducible workloads and comparable settings.

## Roadmap

- [x] Cargo project, version banner, and startup smoke test
- [ ] TCP server and concurrent client connections with Tokio
- [ ] RESP2 parsing and encoding, plus Redis CLI compatibility
- [ ] In-memory key-value storage, Redis commands, and Redis data structures
- [ ] Per-key TTL and automatic expiration
- [ ] Configurable memory limits and LRU and LFU eviction policies
- [ ] Append-only file persistence, snapshots, and crash recovery
- [ ] Primary-replica replication
- [ ] Reproducible performance benchmarks against Redis
- [ ] Automated feature tests, CI/CD, and Docker deployment

## Build and run

Use a stable Rust toolchain with Cargo that supports Rust 2024 (Rust 1.85 or newer). Run these commands from the repository root.

```sh
cargo build
cargo run
```

The program prints the following line.

```text
FerrumDB v0.1.0
```

## Development checks

Install `rustfmt` and Clippy with `rustup component add rustfmt clippy` if your toolchain is missing them.

```sh
cargo fmt --check
cargo check
cargo clippy --all-targets -- -D warnings
cargo test
```

## Current status

Phase 1 provides the executable, startup smoke test, and [architecture proposal](docs/architecture.md). The server, RESP2 support, and database engine are planned work.
