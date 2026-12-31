# Release report for 0.1.0

State on 2026-12-31. **Nothing has been released.** The remaining steps are in [releasing.md](releasing.md). Tests ran on Windows 11 with Rust 1.100.1. CI runs the same suites on Linux and Windows.

## Interface

| Item | Count | Details |
| --- | ---: | --- |
| Commands | 23 | 22 Redis commands and `FERRUMDB.COMPACT`. [List](commands.md) |
| SET options | 7 | NX, XX, EX, PX, EXAT, PXAT, KEEPTTL |
| EXPIRE and PEXPIRE options | 4 | NX, XX, GT, LT |
| INFO sections | 6 | Server, Clients, Memory, Stats, Keyspace, Persistence. Also DEFAULT, ALL and EVERYTHING |
| Other optional arguments | 1 | A message for PING |
| Execution engines | 2 | `mutex` (default), `dedicated` (experimental) |

## Capabilities

- **Persistence:** checksummed append-only journal. Sync policies `always` (default), `everysec` and `no`. Strict recovery by default, and repair of an incomplete last record with a backup on request. Synchronous snapshots, explicit restore, and synchronous journal compaction. [Guarantees](persistence.md)
- **Expiration:** millisecond deadlines, checked on access and removed by a bounded background task. Absolute deadlines survive a restart. [Details](expiration.md)
- **Eviction:** `noeviction` (default), `allkeys-lru`, `allkeys-lfu` and `volatile-ttl`. Victims are exact, and a write that cannot fit evicts nothing. [Details](eviction.md)

## Tests

| Check | Result |
| --- | --- |
| Rust, debug | 425 passed, 0 failed, 7 ignored |
| Rust, release | 425 passed, 0 failed, 7 ignored |
| Rust, all features | 429 passed, 0 failed, 7 ignored |
| Python unit tests | 45 passed |
| Reliability | 13 checks passed on each engine |
| redis-py 8.2.1 | Both scripts passed on both engines |
| Demonstrations | All 11 Python demonstrations passed |
| Benchmark correctness | 153 storage cases and the runner's smoke test passed |
| Docker image | All 6 checks passed |
| Fresh clone | Built on Windows and Linux |
| CI | All 15 jobs passed for commit 6abaa05, before the changes of Phase 11B |

The ignored Rust tests are measurements that run on request. The comparison with real Redis servers was last run on 2026-12-29 and was not repeated. No command code has changed since then.

## Benchmarks

No new measurements were made for this release. Since the Redis comparison, only signal handling, startup options, journal file locking and one line of optional instrumentation changed in the server:

| Result | Value | Source |
| --- | --- | --- |
| GET, 32 clients: mutex, dedicated, Redis 8.12.2 | 461,926, 173,599 and 67,429 per second | [Redis comparison](reliability.md#comparison-with-redis) |
| SET, 32 clients: mutex, dedicated, Redis 8.12.2 | 286,940, 155,030 and 64,883 per second | same |
| SET synced before each reply, 8 clients: mutex, Redis 8.12.2 | 747 and 4,456 per second | same |
| Gain from grouped replies, GET in batches of 16 | 207,905 to 628,007 per second | [Optimization](performance.md) |

They come from one laptop over loopback. They do not show that FerrumDB is faster than Redis in general.

**Engines.** The mutex engine had the higher throughput in the in-memory rows above. With synced writes the two were about equal. In the [engine comparison](execution-engines.md#decision) with 64 clients, it reached 144,962 GETs per second against 99,932, while the dedicated engine cut p99.99 latency from 280 ms to 3.5 ms. Mutex stays the default.

## Dependencies

| Kind | Count | Which |
| --- | ---: | --- |
| Direct, in the program | 1 | `ctrlc` |
| All crates in the program | 5 on Linux, 3 on Windows | Under MIT, or MIT or Apache-2.0 |
| Direct, for development only | 2 | `criterion`, `proptest` |
| Third-party packages in Cargo.lock | 79 | Includes development tools and other platforms |

## Artifacts

| File | Platform |
| --- | --- |
| `ferrumdb-0.1.0-x86_64-pc-windows-msvc.zip` | 64-bit Windows, without a separate Visual C++ runtime |
| `ferrumdb-0.1.0-x86_64-unknown-linux-gnu.tar.gz` | 64-bit Linux with glibc 2.34 or newer |
| `SHA256SUMS` | Checksums of both |

Trial archives were built and checked. The final ones must be built from the released commit, so their checksums are not listed here.

## Audit

- No secrets, personal paths, computer names or generated files are tracked. No file was ever added and later removed in the history of `main`.
- Commits carry the author's name and email address, as Git does by default. Benchmark records name the processor and operating system, which readers need.
- An ordinary build stores the builder's home directory in the program. `scripts/package_release.py` prevents this.
- The recorded benchmark data in `benchmarks/results` is unchanged. Its largest file is 2.5 MB.
- One demonstration had been failing since INFO gained a section. It is fixed, and the reliability checks now run it.

## Version

**0.1.0 is recommended.** It is already the version in `Cargo.toml`. [Why not 1.0.0](releasing.md#version)

## Known limitations

No authentication or TLS, string values only, one database, RESP2 only, and one command at a time. [Security](../SECURITY.md) · [All limits](reliability.md#remaining-limits)
