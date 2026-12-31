# FerrumDB

[![CI](https://github.com/SarthakJagota/ferrum-db/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/SarthakJagota/ferrum-db/actions/workflows/ci.yml)

FerrumDB is an in-memory key-value database written from scratch in Rust. It speaks the Redis wire protocol (RESP2), so `redis-cli` and Redis client libraries can use the commands it supports. The protocol, storage, eviction, journal and server are all implemented here, without an async runtime, a database library or unsafe code in the project.

It is an educational systems project, not a production database. **It has no authentication or TLS**, so it listens on 127.0.0.1 by default. [Security](SECURITY.md)

## Features

- **23 commands** for strings, counters, batches, expiration, snapshots and statistics, with pipelining
- **Expiration** with millisecond deadlines, checked on access and cleaned up in the background
- **Persistence** through a checksummed append-only journal, snapshots, compaction and explicit repair of a damaged tail
- **Memory limits** with exact LRU, LFU and nearest-deadline eviction, or refusal of writes
- **Two execution engines:** one mutex (default) or one thread that owns the database
- **Bounded server:** client limit, timeouts, graceful stop on signals, health check
- **Tested** against real Redis servers, by property tests, and on Linux and Windows in CI

## Architecture

```mermaid
flowchart LR
    C[Clients] -->|RESP2 over TCP| W[One thread per client:<br/>decode, encode, send]
    W -->|one command at a time| E{Execution engine}
    E -->|default| M[Mutex]
    E -->|--engine dedicated| O[Owner thread<br/>with bounded queue]
    M --> S[Store: records,<br/>deadline index, eviction order]
    O --> S
    X[Background expiration] --> E
    S -->|applied changes| J[Append-only journal]
    S --> P[Snapshots]
    J & P -->|recovery at startup| S
```

Each command runs atomically. No thread holds the database while it reads from or writes to a socket. [Documentation by topic](docs/README.md)

## Quick start

You need [Rust](https://rustup.rs) 1.89 or newer.

```sh
git clone https://github.com/SarthakJagota/ferrum-db.git
cd ferrum-db
cargo run --release --locked
```

The server prints `Listening on 127.0.0.1:6380`. In a second terminal, use `redis-cli`, or a demonstration that needs only Python 3:

```sh
redis-cli -p 6380 SET greeting hello
python examples/database_client.py
```

Ctrl+C stops the server.

## Install

```sh
cargo install --locked --path .    # installs the ferrumdb command for your user
cargo build --release --locked     # or only build target/release/ferrumdb
```

`Cargo.lock` fixes every dependency version. There are no published binaries, crates or images yet.

## Configuration

Every setting is a command-line option. `ferrumdb --help` lists all of them.

```sh
ferrumdb                                                      # in memory only
ferrumdb --appendonly yes --appendfsync everysec              # keep data in ferrumdb.aof
ferrumdb --maxmemory 64MiB --maxmemory-policy allkeys-lru     # LRU cache
```

| Option | Default | Purpose |
| --- | --- | --- |
| `--bind`, `--port` | 127.0.0.1, 6380 | Address to listen on |
| `--engine` | `mutex` | `mutex` or `dedicated` |
| `--max-clients` | 128 | Connection limit |
| `--idle-timeout` | 0 (off) | Seconds before a silent client is disconnected |
| `--maxmemory`, `--maxmemory-policy` | unlimited, `noeviction` | Data limit and what to evict |
| `--appendonly`, `--aof-file`, `--appendfsync` | `no`, `ferrumdb.aof`, `always` | Journal |
| `--snapshot-file`, `--restore-snapshot` | none | Where SAVE writes, and what to load at startup |

[Connection and shutdown options](docs/server-lifecycle.md) · [Deployment guide](docs/deployment.md)

## Commands

| Group | Commands |
| --- | --- |
| Strings | `SET` `GET` `MSET` `MGET` `APPEND` `STRLEN` |
| Counters | `INCR` `DECR` `INCRBY` `DECRBY` |
| Keys | `DEL` `EXISTS` `DBSIZE` |
| Expiration | `EXPIRE` `PEXPIRE` `TTL` `PTTL` `PERSIST` |
| Server | `PING` `ECHO` `INFO` `SAVE` `FERRUMDB.COMPACT` |

`SET` accepts `NX` or `XX`, and one of `EX`, `PX`, `EXAT`, `PXAT` or `KEEPTTL`. `EXPIRE` and `PEXPIRE` accept `NX`, `XX`, `GT` and `LT`.

```text
127.0.0.1:6380> SET user:1 Ada
OK
127.0.0.1:6380> SET user:1 Grace NX
(nil)
127.0.0.1:6380> MSET a 1 b 2
OK
127.0.0.1:6380> MGET a b missing
1) "1"
2) "2"
3) (nil)
127.0.0.1:6380> INCRBY a 41
(integer) 42
```

[Every command and its limits](docs/commands.md) · [Differences from Redis](docs/compatibility.md)

### Expiration

```text
127.0.0.1:6380> SET session abc EX 60
OK
127.0.0.1:6380> TTL session
(integer) 60
127.0.0.1:6380> EXPIRE session 30 GT
(integer) 0
127.0.0.1:6380> PERSIST session
(integer) 1
127.0.0.1:6380> TTL session
(integer) -1
```

`GT` refused to shorten the lifetime. [How expiration works](docs/expiration.md)

### Persistence and recovery

```sh
ferrumdb --appendonly yes --aof-file data.aof --snapshot-file data.snap
```

Every change goes to the journal, and starting with the same file replays it. `always` syncs to disk before each reply, `everysec` about once a second, and `no` leaves it to the operating system. `SAVE` writes a snapshot, and `FERRUMDB.COMPACT` shrinks the journal to the live data.

A damaged journal stops the server from starting. If only the last record is incomplete, for example after a power failure, this backs up the file and repairs it:

```sh
ferrumdb --appendonly yes --aof-file data.aof --aof-recovery truncate-tail
```

[Guarantees and file formats](docs/persistence.md)

### Memory limits

`--maxmemory` limits the bytes of keys and values. When a write does not fit:

| Policy | Result |
| --- | --- |
| `noeviction` | The write gets an `OOM` error. Reads and deletions still work |
| `allkeys-lru` | Evicts the least recently used keys |
| `allkeys-lfu` | Evicts the least frequently used keys |
| `volatile-ttl` | Evicts the keys closest to their deadline |

`INFO MEMORY` and `INFO STATS` report use and evictions. The process needs more memory than this limit. [What is counted](docs/memory-management.md) · [Eviction design](docs/eviction.md)

## Docker

```sh
docker build --tag ferrumdb:dev .
docker run --rm --publish 127.0.0.1:6380:6380 --volume ferrumdb-data:/data \
  ferrumdb:dev --appendonly yes --aof-file ferrumdb.aof
```

**Keep `127.0.0.1:` in `--publish`**, or Docker opens the port on every network interface. The image runs as a non-root user and includes a health check. [compose.yaml](compose.yaml) has in-memory, persistent and cache examples. [Docker details](docs/deployment.md#docker)

## Benchmarks

Median commands per second, five runs each, from a [matched comparison](docs/reliability.md#comparison-with-redis) on 2026-12-29:

| 128-byte values | FerrumDB mutex | FerrumDB dedicated | Redis 8.12.2 | Redis, 4 I/O threads |
| --- | ---: | ---: | ---: | ---: |
| GET, 1 client | 23,175 | 13,123 | 22,670 | 12,045 |
| GET, 32 clients | 461,926 | 173,599 | 67,429 | 96,500 |
| SET, 32 clients | 286,940 | 155,030 | 64,883 | 99,399 |
| GET, 32 clients, pipeline of 16 | 1,302,760 | 78,477 | 726,716 | 1,207,798 |
| SET, 32 clients, pipeline of 16 | 671,462 | 70,442 | 671,830 | 998,629 |
| SET, 8 clients, sync before every reply | 747 | 778 | 4,456 | 5,353 |

**This does not show that FerrumDB is faster than Redis in general.** These are 700 ms runs over loopback on one laptop (Core i5-12450H, WSL 2), with the client on the same processor. In the unpipelined multi-client rows FerrumDB used several processor cores where default Redis used one, and Redis does far more per command. Redis was about six times faster when every write is synced.

The dedicated engine had lower throughput in memory. In a separate test with 64 clients it cut the p99.99 latency of GET from 280 ms to 3.5 ms. [Engine comparison](docs/execution-engines.md#decision) · [All benchmarks](docs/README.md#benchmarks)

## Testing

| Check | Status |
| --- | --- |
| Rust tests | 425 passed on Windows and Linux, 429 with all features. 7 more are measurements that run on request |
| Python tests | 45 passed |
| Comparison with Redis 8.12.2 and 7.4.12 | Identical replies except for [documented differences](docs/compatibility.md#comparison-with-real-redis-servers) |
| redis-py 8.2.1 | All 23 commands on both engines |
| Reliability | 13 checks per engine, including crashes, corruption, hostile input and shutdown under load |
| CI | Linux and Windows, minimum Rust version, Docker image |

Everything except the comparison with Redis runs in [CI](.github/workflows/ci.yml). [How to run each check](docs/testing.md) · [Results and defects found](docs/reliability.md)

## Limitations

- No authentication, access control or TLS.
- String values only, one database, no transactions, scripting, pub/sub, replication or clustering.
- RESP2 only. Inline commands and RESP3 are not supported.
- One command runs at a time. A large value, a snapshot or a slow disk sync delays every client.
- Each client uses a thread. Connection buffers do not count toward `--maxmemory`.
- Not tested: power loss, macOS, ARM, network filesystems, and runs longer than a few minutes.

[Full list](docs/reliability.md#remaining-limits)

## Documentation

[Overview by topic](docs/README.md) · [Commands](docs/commands.md) · [Compatibility](docs/compatibility.md) · [Deployment](docs/deployment.md) · [Testing](docs/testing.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)

## Roadmap

- More data types, such as hashes and lists
- Authentication and TLS, before any use beyond one computer
- Grouped disk syncs for faster durable writes
- Primary-replica replication
- Asynchronous socket I/O, if measurements support it

These are ideas without dates. [Project history](docs/development-status.md)

## License

The owner has not chosen a license yet. Until then, no permission to use, copy or distribute this code is granted beyond what [GitHub's terms](https://docs.github.com/en/site-policy/github-terms/github-terms-of-service#5-license-grant-to-other-users) allow.
