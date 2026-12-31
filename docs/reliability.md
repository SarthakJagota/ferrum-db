# Compatibility and reliability report

This report covers the final validation of FerrumDB 0.1.0 (Phase 10B, 29 December 2026). It lists what was checked, the four defects that were found and fixed, the audit, a matched comparison with Redis, and what remains limited. FerrumDB is an educational project and is not suitable for production.

**Summary**

- Replies matched Redis 8.12.2 and 7.4.12 byte for byte on the shared commands, apart from a [short list of exact differences](compatibility.md#comparison-with-real-redis-servers).
- Eleven black-box reliability checks passed on both engines, on Windows and on Linux. Two were added later, for stop signals and for the demonstration clients.
- Four defects were fixed: a server shutdown when file descriptors ran out, 44 ms pipeline stalls on Linux, missing directory syncs, and one wrong error precedence.
- FerrumDB is faster than Redis in some of the measured settings and slower in others. [The comparison](#comparison-with-redis) states each one and the processor time it cost.

## Defects found and fixed

### Running out of file descriptors stopped the server

Any unexpected `accept` error ended the listener and shut the server down, disconnecting every client. With a limit of 40 descriptors and 60 connections, both engines exited with `Too many open files (os error 24)`. The server now reports the error once, keeps serving, and tries again after 50 ms or when a connection closes. In the same experiment the existing client kept working and new clients could connect after others left. Regression test: `a_live_listener_survives_accept_errors_and_a_finite_source_reports_them`.

### Small replies waited for an ACK

FerrumDB did not set `TCP_NODELAY`. When the replies to one pipeline needed more than one send, Nagle's algorithm held the second send until the client's delayed ACK arrived. On Linux that cost 44 ms per batch. The dedicated engine sends replies in several parts most often, so nearly every batch stalled. Earlier work missed it because it ran on Windows, or on one command per round trip.

Median of three runs on Linux, 128-byte values, commit `690fe8d` against the fixed build ([raw data](../benchmarks/results/redis_comparison/nodelay.csv)):

| Dedicated engine, depth 16 | Before | After | Median batch latency before | After |
| --- | ---: | ---: | ---: | ---: |
| GET, 1 client | 388/s | 23,771/s | 43,972 µs | 622 µs |
| GET, 8 clients | 3,036/s | 83,579/s | 44,021 µs | 1,444 µs |
| SET, 1 client | 388/s | 22,347/s | 43,984 µs | 631 µs |
| SET, 8 clients | 3,061/s | 80,296/s | 44,004 µs | 1,512 µs |

The other twelve settings showed no consistent change in throughput. With eight mutex clients at depth 16, median batch latency rose from about 82 to 114–128 µs. A matched check on Windows with six settings found no regression. Regression test: `client_sockets_never_hold_back_small_replies`.

### New journals and tail backups lacked a directory sync

Syncing a file does not persist its name on Linux. FerrumDB synced the parent directory for snapshots and compacted journals, but not for a newly created journal or a tail backup. A power loss could therefore have removed a new journal even after synchronous writes were acknowledged. Tracing `fsync` calls confirmed the gap, and confirmed that both paths now sync the directory. No real power loss was tested.

### SET reported the wrong one of two errors

For `SET k v EX abc WAT`, Redis reports the bad option. FerrumDB reported the bad number. The differential test found this. FerrumDB now validates all options first.

## Reliability checks

[`tests/reliability.py`](../tests/reliability.py) drives the release executable from outside. Every server has explicit limits and a temporary directory. These are the results of the complete Windows run, which took 84 seconds. The same checks passed on Linux.

| Check | What it requires | Mutex | Dedicated |
| --- | --- | --- | --- |
| `mixed` | 8 clients, 1 MiB LRU budget, live journal, repeated compaction, short lifetimes. No wrong value, no growth in memory or handles, and all persistent keys equal after restart | 523,485 operations in 20 s | 460,644 operations in 20 s |
| `increments` | 16 clients, pipelined. Every result returned exactly once | 32,000 | 32,000 |
| `conditional` | 16 clients race on SET NX. One winner each, and its token is stored | 200 races | 200 races |
| `large` | Three concurrent 16 MiB binary values. Limits refuse one byte more | Passed | Passed |
| `malformed` | 600 connections with broken or mutated RESP2. Data intact, no panic | Passed | Passed |
| `churn` | 1,500 connections that close cleanly, vanish or reset. No leak, all slots reusable | 66 → 66 handles | 66 → 66 handles |
| `expiration` | 20,000 keys that nobody reads. Maintenance removes them all and keeps 100 live keys | 1.6 s | 1.5 s |
| `eviction` | Six writers under each of the four policies. Usage never exceeds 256 KiB | Passed | Passed |
| `recovery` | Four process kills during synchronous writes. No acknowledged write lost | 8,292 writes | 8,534 writes |
| `corruption` | 40 bit flips and 20 truncations of journals and snapshots, plus foreign files. All refused without changing the file. Tail repair keeps an exact backup | Passed | Passed |
| `shutdown` | Shutdown under load. Every acknowledged write recovered | 132 ms | 95 ms |

```bash
cargo build --release
python -B tests/reliability.py
python -B tests/reliability.py --only mixed --seconds 600
```

A separate Linux experiment limited the journal to 4 KiB, so the operating system cut an append short. Both engines refused the write, stopped, and left all 30 acknowledged writes recoverable. Strict recovery refused the partial record, and `truncate-tail` repaired it.

The longest mixed run was 20 seconds per engine. It can show a fast leak, not one that needs days.

## Audit

| Topic | Result |
| --- | --- |
| Unsafe Rust | None. `Cargo.toml` now forbids it for the library, tools and tests. There were no runtime dependencies at the time of this audit. The executable has since gained `ctrlc`, for [signals](server-lifecycle.md#signals), and that crate and its own dependencies contain unsafe code. |
| `unwrap` and `expect` in production code | No `unwrap` on input, network or file results. The remaining `expect`, `assert` and `panic` sites guard internal invariants, such as an index that must match the map. If one fails, the mutex is poisoned or the owner stops, and the server refuses further commands instead of using damaged state. |
| Integer overflow | Wire lengths, integers, counters and deadlines use checked arithmetic. Statistics saturate. File offsets add lengths that were already bounded and read. |
| Memory allocation | Declared sizes never cause an allocation. Buffers grow with received bytes up to 32 MiB per request. Journal frames are limited to 64 MiB and checked against the file size first. [Remaining limits](#remaining-limits) |
| Queue growth | The owner's inbox holds at most the configured capacity, 1,024 messages by default. Each connection has one request in flight. |
| Deadlocks | A thread holds the database lock during a command, including its journal write and sync, and never during socket I/O. The lifecycle lock is a leaf: no other lock is taken while it is held. The owner never waits to deliver a reply. |
| Resource leaks | Handles and memory were stable in the churn and mixed checks. Finished worker threads are joined, and their number is bounded by the client limit. |
| File paths | Symbolic links, directories and other special files are refused. New files are private to the user on Unix. Temporary files never replace an existing name. An existing file must carry the right header before SAVE overwrites it. |
| File formats | Both formats have a version, bounded lengths and checksums. Checksums detect accidents, not deliberate changes. |
| Partial writes | A failed or partial append stops the server. Snapshots and compactions become visible only through a rename, after a sync. |
| Failure recovery | Strict recovery refuses any damage. Tail repair is explicit, only removes an incomplete last record, and makes a backup first. |
| Default exposure | 127.0.0.1. Another address needs an explicit `--bind` and prints a warning. |

## Security and exposure

**FerrumDB has no authentication, no access control and no TLS.** Anyone who can connect can read, change and delete all data, make the server write its configured snapshot, and use its memory and connection slots.

The executable listens on 127.0.0.1 by default. Other users and programs on the same computer can still connect. `--bind`, or `ServerConfig` in a Rust program that embeds the server, can select another address. It exists for containers. Do not use it on a network, and do not forward the port, without a separate layer that authenticates and encrypts. Journals and snapshots are not encrypted.

## Comparison with Redis

The [runner](../benchmarks/redis_comparison.py) compared both FerrumDB engines with Redis 8.12.2, once with its default single I/O thread and once with `--io-threads 4`.

**What was equal.** One computer (Core i5-12450H, WSL 2, kernel 6.6), the same load client with the same bytes and reply checks, the same keys, value sizes, clients and pipeline depth, a 1 GiB memory limit with `noeviction`, the same fsync policy, snapshots off, and 2,000 warmup commands per client (100 with `always`). Each setting ran five times for 700 ms on a fresh server, in rotating order: 440 runs. The client shares the processor with the server.

Median commands per second. Values are 128 bytes unless stated:

| Workload | FerrumDB mutex | FerrumDB dedicated | Redis | Redis, 4 I/O threads |
| --- | ---: | ---: | ---: | ---: |
| GET, 1 client, depth 1 | 23,175 | 13,123 | 22,670 | 12,045 |
| GET, 1 client, depth 16 | 294,825 | 25,568 | 284,223 | 163,949 |
| GET, 8 clients, depth 1 | 124,316 | 48,191 | 66,224 | 53,201 |
| GET, 8 clients, depth 16 | 1,009,413 | 85,760 | 723,422 | 688,390 |
| GET, 32 clients, depth 1 | 461,926 | 173,599 | 67,429 | 96,500 |
| GET, 32 clients, depth 16 | 1,302,760 | 78,477 | 726,716 | 1,207,798 |
| SET, 1 client, depth 1 | 22,808 | 12,780 | 21,724 | 11,735 |
| SET, 1 client, depth 16 | 261,111 | 22,842 | 269,519 | 162,592 |
| SET, 8 clients, depth 1 | 118,635 | 46,340 | 66,162 | 50,994 |
| SET, 8 clients, depth 16 | 718,979 | 80,729 | 657,127 | 660,311 |
| SET, 32 clients, depth 1 | 286,940 | 155,030 | 64,883 | 99,399 |
| SET, 32 clients, depth 16 | 671,462 | 70,442 | 671,830 | 998,629 |
| INCR one key, 8 clients, depth 1 | 114,203 | 41,102 | 51,225 | 46,442 |
| INCR one key, 8 clients, depth 16 | 640,829 | 78,465 | 755,983 | 733,834 |
| INCR one key, 32 clients, depth 16 | 577,486 | 79,894 | 738,364 | 1,202,867 |
| GET, 8 clients, depth 1, 16 KiB | 82,212 | 43,763 | 52,624 | 44,624 |
| SET, 8 clients, depth 1, 16 KiB | 76,966 | 43,210 | 54,670 | 48,083 |
| SET, 8 clients, depth 1, fsync everysec | 72,887 | 44,582 | 62,683 | 51,362 |
| SET, 8 clients, depth 1, fsync always | 747 | 778 | 4,456 | 5,353 |

The [summary](../benchmarks/results/redis_comparison/summary.csv) holds all 22 settings with ranges, latency and processor use, and [every run](../benchmarks/results/redis_comparison/runs.csv) is recorded.

What these numbers support:

- **One client:** the mutex engine and default Redis are about equal.
- **8 or 32 clients, one command per round trip:** the mutex engine completed more commands than either Redis setup. It used 3.5 to 6 processor cores there, and default Redis used one. With eight GET clients FerrumDB completed about 35,000 commands per second per core, and default Redis about 68,000.
- **32 pipelining clients:** Redis with four I/O threads was clearly ahead on SET and INCR, and close on GET.
- **`fsync always`:** Redis was about six times faster. It syncs the writes of all waiting clients together, while FerrumDB syncs each command. Redis also uses `fdatasync` and FerrumDB `fsync`.
- **The dedicated engine** was slower than default Redis everywhere except with 32 clients at depth 1. It hands each command to another thread and back.

These results do not show that FerrumDB is faster than Redis in general. They cover small datasets, short runs, one virtual machine and loopback traffic. Ranges were wide in some settings. FerrumDB also does far less than Redis on each command.

To reproduce on Linux, build both servers and the load client, then:

```bash
cargo build --release --bin ferrumdb --example network_benchmark
python3 -B benchmarks/redis_comparison.py --ferrumdb target/release/ferrumdb \
  --redis-server /path/to/redis-server --load target/release/examples/network_benchmark \
  --data target --out target/redis-comparison
```

## Remaining limits

- **Memory.** `maxmemory` limits stored keys and values. It does not limit connection buffers. One client can make the server hold a 32 MiB request and a 32 MiB reply, so 128 clients could use about 8 GiB. If the operating system refuses memory, the process ends.
- **Slow clients.** Idle disconnection is off by default. A client that sends one byte at a time keeps its slot even when it is on.
- **Large commands.** One command runs at a time. SAVE, compaction, a slow sync or a 16 MiB value delays everyone else.
- **Fairness.** With many busy clients on the mutex engine, one can wait up to about a second. [Tail latency](tail-latency.md)
- **Stopping.** [Signals](server-lifecycle.md#signals) stop the server gracefully. SIGKILL ends it at once. Synchronous writes survive that. With `everysec` or `no`, writes that were not yet synced depend on the operating system.
- **Empty journal.** If the process dies between creating a journal and writing its 12-byte header, the next start refuses the file. It holds no data and can be deleted.
- **Not tested:** power loss, network filesystems, big-endian machines, macOS, runs longer than a few minutes, and real networks.
