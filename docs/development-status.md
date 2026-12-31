# FerrumDB development status

## Resume here

- **Complete:** Phases 1 through 11. Phase 11B prepared the first release, which has not been published. [Release report](release-report.md) · [Remaining steps](releasing.md)
- **Current features:** 23 RESP2 commands, mutex (default) and dedicated engines, expiration, AOF, snapshots, compaction, recovery, memory budgets, four eviction policies, graceful stop on signals, `--bind` and `--health-check`.
- **Dependencies:** the executable uses `ctrlc` for signals. The library code uses only the standard library.
- **CI:** all 15 jobs passed on GitHub on 2026-12-30, on Linux and Windows, for commit 6abaa05.
- **Before a release:** the owner must choose a license and turn on private vulnerability reporting.
- **Run test suites one at a time.** With several suites competing for the processor, `repeated_finite_servers_join_and_start_with_fresh_state` can exceed its 5-second limit. It takes about 10 ms alone.
- **Next steps from the roadmap:** more data structures and replication. Authentication and TLS would be needed before any use on an untrusted network.

## Phase 11B

The README became a short overview, and its details moved to [commands](commands.md), [protocol](protocol.md), [storage](storage.md) and [testing](testing.md). A [topic index](README.md), [changelog](../CHANGELOG.md), [contributing guide](../CONTRIBUTING.md) and [security policy](../SECURITY.md) are new. `tests/check_docs.py` checks links in CI, and `scripts/package_release.py` builds release archives. No server code changed.

The audit found no secrets, personal paths or generated files in the repository or its history. It did find that an ordinary build stores the builder's home directory in the program, inside panic messages of dependencies. The packaging script removes such paths and refuses a program that contains them.

## Phase 11A

[CI](../.github/workflows/ci.yml) covers Linux and Windows with read-only permissions and actions pinned to commits. The [Docker image](deployment.md) is a two-stage build on distroless Debian, runs as a non-root user and has a health check. SIGTERM, SIGINT and SIGHUP drain the server. This was checked with real signals on Linux and in the container, and with Ctrl+Break on Windows.

The intermittent failure of `idle_deadline_renews_on_partial_input_and_reclaims_capacity` came from the test process. With 12 tests at once on Windows, thread starts and joins sometimes stalled for over a second, longer than the test's 700 ms limit. It never failed in 20 runs with 4 or 8 test threads, or in 8 runs alone. The server was not changed. The test now runs without the others in its suite, with the same limits and exact counts, and passed 50 of 50 runs. Why Windows stalls there is still unknown. In a separate server process under connection churn, new connections took at most about half a second.

Running every CI step on Linux for the first time found more problems, now fixed:

- With the `lock-metrics` feature, a connection whose peer had already left was dropped before its command ran.
- The journal lock was released only by closing the file. On Unix, a process being started by another thread could keep it held for a moment. The server starts no processes, so this affected the unit tests and could affect embedding programs. The lock is now released explicitly.
- `final_runner.py` copied programs without their execute permission.
- The large-value reliability check mistook memory kept by glibc for memory in use. It now makes glibc return large blocks, and its limit fell from 64 to 32 MiB.

## Phase 10B and Phase 10 completion

FerrumDB was compared reply by reply with Redis 8.12.2 and 7.4.12 on both engines. Only the documented differences remain. Eleven reliability checks passed on both engines, on Windows and Linux. Four defects were fixed: running out of file descriptors stopped the server, pipelines stalled for 44 ms on Linux without `TCP_NODELAY`, new journals and tail backups lacked a directory sync, and SET reported the wrong one of two errors. Unsafe Rust is now forbidden by a lint. [Report, audit, Redis comparison and limits](reliability.md) · [Compatibility matrix](compatibility.md)

The project has **423 default Rust tests**, **427 all-feature Rust tests** and **45 Python tests**, plus seven ignored measurements. The debug, release and all-feature suites passed completely on Windows, and the debug suite passed on Linux. The redis-py 8.2.1 checks passed on both engines.

## Phase 10A

Replies to pipelined commands now share a send, limited to 64 KiB or 250 µs of waiting. Journal frames use a faster checksum with the same values and format. Pipelined throughput rose about 1.6 to 3.8 times on in-memory GET, SET and INCR. The 300 ms stalls seen in 52 of 60 earlier pipelined mutex runs did not recur. Single commands per round trip did not change measurably. A flat deadline index was tested and rejected. [Measurements, method and limits](performance.md)

The project has **421 default Rust tests**, **425 all-feature Rust tests** and **36 Python tests**, plus seven ignored measurements. All 417 Phase 9B test names remain. The default debug and all-feature suites passed completely. The release suite had one failure, the intermittent idle-deadline test above. The redis-py 8.2.1 checks passed on both engines, and old and new builds recovered each other's journals.

## Phase 9B and Phase 9 completion

`--maxmemory-policy` accepts `noeviction`, `allkeys-lru`, `allkeys-lfu` and `volatile-ttl` on both engines. Victims are exact. LRU and LFU use a linked slab with one node per key, and `volatile-ttl` uses the deadline index. A write that cannot fit evicts nothing. Evictions share the write's AOF frame, and INFO reports `evicted_keys`. [Design, Redis differences, demonstration and limits](eviction.md)

The project has **416 default Rust tests**, **420 all-feature Rust tests** and **29 Python tests**, plus one ignored measurement. All 387 Phase 9A default test names remain. In the final parallel run the default debug suite passed completely. The release and all-feature suites each had one failure, the intermittent test above. The reference model matched 5,000 eviction histories. The redis-py checks passed for every policy on both engines, and the caching demo gave identical counts on both.

## Phase 9A

Both engines enforce an optional logical dataset budget through `--maxmemory` and `noeviction`. Recovery keeps live data intact above a newly lowered budget. The bounded pressure pass can reclaim already-due keys, and INFO reports the limit, usage, headroom and rejections. FerrumDB still serves 23 RESP2 commands with zero external production dependencies. [Memory management and measured results](memory-management.md)

Verification passed **387 default and release Rust tests**, **391 all-feature Rust tests** and **25 Python tests**. All 373 Phase 8C default test names still pass. The fixed-seed reference model passed 5,000 memory-budget histories. Both engines passed the live noeviction demo, redis-py checks, concurrent AOF admission tests and recovery checks.

## Phase 8C

Both engines support synchronous SAVE and FERRUMDB.COMPACT. Snapshots restore explicitly and can seed a fresh journal. Compaction keeps the v1 journal format and uses a stable path lock across same-directory replacement. The server now supports 23 RESP2 commands and continues to default to the mutex engine with persistence disabled. [Format and recovery precedence](persistence.md#database-snapshots-and-aof-compaction)

Phase 8 is complete. Verification passed **373 default and release Rust tests**, **377 all-feature Rust tests** and **25 Python tests**. All 357 Phase 8B default tests still pass. The 23-command redis-py checks, crash and publication fault tests, and benchmark smoke runs passed. Release trials at 1,000 and 5,000 base keys measured snapshot and compaction stalls alongside the reduction in journal size and replay time. [Measurements and reproduction](persistence.md#phase-8c-demonstration-and-measurements)

## Phase 8B

Both engines support `always`, `everysec` and `no` synchronization with persistence disabled by default. Strict startup validates an entire journal. Explicit incomplete-tail repair backs up the original and synchronizes the truncated journal. Recovery writes and synchronizes expiration deletions before serving, so a later backward clock adjustment cannot recover those deleted keys from the journal. [Durability and startup behavior](persistence.md)

Verification passed 357 default and release Rust tests, 361 all-feature Rust tests and 25 Python tests. All 342 Phase 8A default tests still pass. The 21-command redis-py matrix, crash suite and restart demonstrations passed on both engines. [Process crash demonstration and four-policy measurements](persistence.md#phase-8b-demonstration-and-measurements)

## Phase 8A

FerrumDB 0.1.0 supports optional append-only persistence on both engines. Its binary journal stores applied effects with absolute deadlines. Startup validates and replays complete batches, then drops due keys before starting maintenance. The default mode keeps all data in memory. Enabled journals support synchronous `always` and deferred `no` policies. [Format, durability and limits](persistence.md)

Verification passed 342 default and release Rust tests, 346 all-feature Rust tests and 25 Python tests. All 326 Phase 7E default test names were retained. The restart demonstration recovered nine records and 345 bytes on each engine. [Demonstration and matched SET measurements](persistence.md#phase-8a-demonstration-and-measurements)

## Phase 7E and Phase 7 completion

Expiration verification is complete. All 323 Phase 7D default Rust tests were retained. The current project passes 326 default and release Rust tests, 330 all-feature Rust tests and 25 Python tests. redis-py verified all 21 RESP2 commands on both engines. The model passed 5,000 histories and the stress tests confirmed that repeated deadline changes do not accumulate index entries. [Expiration verification and release measurements](expiration.md#phase-7e-verification)

The server still uses physical key counts in DBSIZE and INFO. Due keys can remain in those counts until a keyed lookup or a maintenance batch reclaims them. Phase 8A implements the proposed recovery model. [Persistence design](persistence-design.md)

## Phase 7D

Active expiration runs in bounded batches on both engines. The ordered index has one entry per physically stored volatile key. The default schedule removes up to 128 keys every 100 ms, while a zero interval disables the scheduled cleaner. [Index and maintenance design](expiration.md#active-expiration)

Phase 7D verification passed 323 default Rust tests, 323 release tests, 327 all-feature tests and 25 Python tests. Both redis-py scripts passed on both engines. The loopback demonstration reclaimed 1,000 unvisited keys per engine and preserved all four persistent controls. [Demonstration and measurement](expiration.md#observed-demonstration-and-measurement)

## Phase 7C

FerrumDB 0.1.0 serves 21 RESP2 commands. The mutex is the default execution engine and the dedicated database owner is experimental. Both engines share the same SET implementation and in-memory storage.

SET accepts NX or XX and one of EX, PX, EXAT, PXAT or KEEPTTL. The server validates the suffix before accessing the key. Value and deadline changes are atomic with respect to other commands. Deadlines are absolute Unix milliseconds and are checked when a command accesses a key. [Expiration behavior](expiration.md) · [Compatibility matrix](compatibility.md)

Phase 7C verification passed 315 default Rust tests, 315 release tests, 319 all-feature tests and 25 Python tests. The Rust suites exercise the deterministic clock, both engines and an independent model for histories containing SET expiration options. The optional redis-py scripts verified all 21 commands on both engines, including concurrent SET NX with an expiration. Run the live session demo with `python -B examples/expiration.py` while FerrumDB listens on loopback.

The server also uses lazy expiration on foreground access. Due records remain in physical counts until reclaimed. Snapshots, eviction and replication are future work.
