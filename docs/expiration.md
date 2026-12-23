# Lazy key expiration

The lazy expiration engine serves five expiration commands and the expiration options on SET. Run `cargo run` and then `python -B examples/expiration.py` in another terminal to see live replies before and after a deadline. For exact millisecond boundaries, run `cargo test --lib set_expiration`.

## SET with expiration

The suffix of `SET key value` accepts at most one condition (`NX` or `XX`) and one option from this table. Either group can come first. A numeric operand must immediately follow its option.

| Option | Deadline on success |
| --- | --- |
| None | Clear the previous deadline |
| `EX seconds` | Relative seconds |
| `PX milliseconds` | Relative milliseconds |
| `EXAT unix-seconds` | Absolute Unix seconds |
| `PXAT unix-milliseconds` | Absolute Unix milliseconds |
| `KEEPTTL` | Keep the live deadline. A missing key is created without a deadline. |

SET parses ASCII case-insensitive option names and canonical signed 64-bit decimal integers. All four numeric options require a positive input. Seconds are converted with checked multiplication. Relative options add the duration to the command's Unix millisecond sample using checked arithmetic. Duplicate options, incompatible options and missing option operands produce a syntax error. A numeric value that fails validation, a value over 16 MiB, or an unavailable required clock produces a RESP error before cleanup or mutation. [Redis SET reference](https://redis.io/docs/latest/commands/set/)

The store samples time at execution, after the worker acquires the mutex or after the owner dequeues the command. All four numeric options require a sample. KEEPTTL and membership conditions need a sample when the target has a stored deadline. With a valid sample the store first treats due records as missing, then applies NX or XX. Rejected conditions preserve live values and deadlines. A successful live write installs the value and deadline together. Each accepted `EXAT` or `PXAT` at or before the sample returns `OK` and leaves the key absent. [Redis SET past-deadline path](https://github.com/redis/redis/blob/unstable/src/t_string.c#L140-L166)

An accepted already-due SET counts as one successful write and one immediate expiration. Its replacement buffers never contribute to retained bytes or peak dataset size. If an earlier record was already due, that record can also contribute one lazy expiration. Rejected writes leave a live record's accounting intact. SET options install at most one deadline per record, so an old deadline cannot expire a replacement value.

## Public commands

| Command | Result |
| --- | --- |
| `EXPIRE key seconds [options]` | Integer `1` if applied. Missing keys and unmet conditions yield `0`. |
| `PEXPIRE key milliseconds [options]` | Same result with millisecond input. |
| `TTL key` | Remaining time rounded to the nearest second. At 499 ms it returns 0 and at 500 ms it returns 1. |
| `PTTL key` | Remaining time in milliseconds. |
| `PERSIST key` | Integer `1` if a live deadline was removed, otherwise `0`. The value is preserved. |

TTL and PTTL both return `-2` for missing or expired keys and `-1` for persistent keys. [Redis command reference](https://redis.io/docs/latest/commands/expire/) · [Redis rounding implementation](https://github.com/redis/redis/blob/7.2/src/expire.c#L632-L652)

| Option | Condition on an existing, live key |
| --- | --- |
| `NX` | The key is persistent. |
| `XX` | The key has a deadline. |
| `GT` | The proposed deadline is strictly later. A persistent key counts as infinite. |
| `LT` | The proposed deadline is strictly earlier. A persistent key counts as infinite. |

`XX` can be combined with `GT` or `LT` in either order. `NX` cannot be combined with another condition, and `GT` and `LT` are incompatible. Repeating a flag has the same effect as giving it once. Command and option names are ASCII case-insensitive. Durations are signed 64-bit decimal integers. Unknown or incompatible arguments produce a RESP error before storage is accessed. [Redis option parser](https://github.com/redis/redis/blob/7.2/src/expire.c#L447-L491)

A failed condition leaves the live record intact. A duration of zero or less deletes the value immediately if the condition passes. A key whose old deadline is already due is reclaimed as a lazy expiration and the command treats it as missing.

## Active expiration

| CLI option | Default | Behavior |
| --- | --- | --- |
| `--expiry-interval-ms` | 100 | Monotonic delay between maintenance attempts. A value of 0 leaves lazy expiration enabled and disables scheduled cleanup. |
| `--expiry-batch-size` | 128 | Maximum keys removed per cycle. Accepted range is 1 through 65,536, including when maintenance is disabled. |

Each cycle with an indexed deadline samples the wall clock once. It removes at most the batch budget and stops at the first future deadline. A failed clock sample records one clock error and leaves records and the index intact. An empty index requires no wall-clock sample. Each interval starts after the preceding attempt finishes.

The mutex worker waits for a tick or shutdown on the lifecycle condition variable. It skips the database lock when its scheduling hint says there are no deadlines. The dedicated owner uses a timed inbox wait and also checks the schedule after processing each request. The listener joins maintenance during teardown. [Execution and shutdown details](concurrency.md#active-expiration-and-shutdown)

## Deadline index design

The primary map still owns one inline `Option<NonZeroU64>` deadline per entry. The secondary index groups binary keys by deadline in a `BTreeMap<NonZeroU64, BTreeSet<Vec<u8>>>`. Every physically stored volatile key has exactly one corresponding index entry with the same deadline and key bytes. Persistent keys have none. Each bucket is nonempty. The current index count and duplicate key buffer capacity are maintained at insertion and removal.

| Design | Finding due work | Updates, space and trade-offs |
| --- | --- | --- |
| Bounded sampling | Tests a bounded sample. No earliest-deadline lookup. | Simple deadline writes, with cleanup coverage depending on the sample. Volatile-only sampling needs a collection of volatile keys. |
| Binary heap with stale entries | Constant-time minimum peek. Retrieving due records can also require processing stale nodes. | Logarithmic push and pop. Replacement can accumulate key copies and needs generation checks or heap rebuilding. |
| Ordered tree (implemented) | Finds the earliest bucket directly. Stops when the head is in the future. | Logarithmic tree updates. One key copy per volatile record, tree nodes and bucket overhead. No stale nodes after completed operations. |
| Indexed priority queue | Constant-time minimum peek. | Logarithmic heap updates plus an index of key-to-position mappings. Lower per-deadline bucket overhead, with additional logic to keep heap positions and keys consistent. |

Let D be the number of distinct deadlines, B the number of keys sharing the deadline and K the length of a key. Insertion, replacement and removal use O(log(D + 1) + log(B + 1)) tree work in comparisons. Comparing binary keys can cost O(K). Popping each due record also hashes its K bytes for the primary map lookup. A no-op cycle checks only the first deadline. A bounded cycle does at most one successful pop per removal and one additional head check. Snapshot counters remain O(1). The extra space is O(volatile keys + distinct deadlines + indexed key bytes). [Rust collections performance](https://doc.rust-lang.org/std/collections/index.html)

Replacing a deadline moves the old index key allocation to the new bucket. PERSIST, ordinary SET, DEL, clear, and lazy and active cleanup all remove obsolete entries. KEEPTTL reuses the existing index entry. Recreating a key cannot inherit an old deadline. Equal deadlines are processed in binary key order. AOF recovery reconstructs the index from stored deadlines. Future eviction can reuse the same removal path as DEL.

## Clock and execution boundary

The [clock and metadata API](../src/storage/expiration.rs) are crate-private. The command layer parses requests and maps the typed storage outcomes to RESP. `expire_after` handles condition checks and deadline assignment. `lifetime` returns `Missing`, `Persistent` or `Volatile { deadline_ms, remaining_ms }`. `persist` reports whether it removed a deadline. Test builds also expose a helper for setting absolute deadlines.

Production uses `SystemTime::now().duration_since(UNIX_EPOCH)`. Conversion truncates sub-millisecond fractions and checks that the millisecond count fits in `u64`. EXPIRE uses checked multiplication to convert seconds to milliseconds. The relative deadline must fit the signed 64-bit Unix millisecond range after checked addition. Either arithmetic overflow returns an invalid-expire-time error before any cleanup or mutation. All five public expiration commands return `ERR expiration clock unavailable` on a failed clock sample. Ordinary infallible lookups skip time-based cleanup on a failed clock sample. This may temporarily expose a due value or allow an explicit write to replace it. A clock failure cannot turn into a sweep of all keys. A valid forward adjustment can make many records due. A backward adjustment can delay expiration or make an unvisited record accessible again. Deleted records never reappear.

Absolute timestamps can survive restarts. A future snapshot or log should save absolute deadlines alongside values, discard records due at load time and preserve any still-future timestamp. Replaying a relative duration from restart would extend its lifetime. Monotonic `Instant` remains appropriate for uptime, socket timeouts, drain deadlines and elapsed benchmark durations. It has no portable Unix origin.

The production clock has no dynamic dispatch. Test builds also allow a per-store atomic millisecond counter. Tests can advance it explicitly or make it tick on each observation. No timer threads or sleeps are involved.

The default engine holds the server mutex when a storage method begins. The dedicated owner executes that same method after dequeue. Arguments are validated before applying a batch. Every keyed storage operation that needs time takes **one** sample and passes it through all keys. No timestamp travels in the queue. Separate pipelined commands can have different timestamps. No other command can observe cleanup halfway through a mutation.

## Lookup lifecycle

This diagram describes ordinary keyed access. The five public expiration commands always sample time and return an error on an invalid sample.

```mermaid
flowchart TD
    A[Begin keyed operation under exclusive store access] --> B{Any stored deadlines?}
    B -- No --> H[Use normal key semantics]
    B -- Yes --> C[Sample Unix milliseconds once]
    C --> D{Valid sample?}
    D -- No --> E[Defer time-based cleanup for ordinary operations]
    E --> H
    D -- Yes --> F{Key has deadline at or before sample?}
    F -- No --> H
    F -- Yes --> G[Remove entry and account for one lazy expiration]
    G --> I[Continue as missing]
    H --> J{More keys?}
    I --> J
    J -- Yes, valid sample --> F
    J -- Yes, no sample --> H
    J -- No --> K[Complete command and return reply]
```

Expired means `now_ms >= deadline_ms`. For a key due at 1010, a read at 1009 succeeds and a read at 1010 reclaims it. At 1011 there is no record left to charge again. A later SET creates an independent record. FerrumDB retains its Phase 7A inclusive deadline boundary. Redis 7.2 treats a stored key as due when the current millisecond is strictly later. [Redis lazy lookup implementation](https://github.com/redis/redis/blob/7.2/src/db.c#L1607-L1622)

Keyed reads now need `&mut Store` because they can free buffers. A temporary shared map lookup ends after testing the deadline. `remove_entry` then transfers the stored key and entry to the cleanup path, including the actual retained capacities. GET borrows the surviving value. Rust prevents another mutation while that reference is in use. MGET completes all removals before collecting references in input order. The command handler checks the response budget before copying payloads into owned reply frames. The borrow ends before encoding or socket I/O.

## Command behavior

| Command | Effect |
| --- | --- |
| GET, STRLEN | Due values yield null or zero. Live strings retain their exact bytes. |
| EXISTS, MGET | Each live occurrence counts or returns a value, including duplicates. Due keys give zero contributions or ordered nulls. |
| SET | A due record is absent for NX and XX. The expiration policy clears, retains or replaces the deadline when the condition passes. |
| MSET | Validate all pairs and lengths first. Each applied pair clears its old deadline. The final duplicate wins. |
| DEL | Only live removals count. A duplicate cannot delete twice. A due record is charged to expiration. |
| INCR, DECR, INCRBY, DECRBY | Start at zero after expiry. A successful live update changes only the payload. Bad integers and overflow preserve value and deadline. |
| APPEND | Check expiration, validate combined length and append under one borrow. A live key keeps its deadline and can reuse capacity. A missing key takes the suffix. The network limit remains 16 MiB. |
| PING, ECHO | No storage access or expiration clock read. |
| DBSIZE, INFO | Physical snapshots without expiration scans. |

Protocol and batch validation failures before storage access leave all records alone. A keyed operation can still reclaim a due key before a later failure, for example a rejected XX or an oversized MGET response. Cleanup is final. Failed writes never alter a live value or its deadline.

## Snapshots and accounting

DBSIZE, `len` and INFO KEYSPACE report physical entries. Unvisited expired records can make this larger than the logically accessible set. `expires` counts physical records with deadlines, including those already due. An empty db0 row is omitted. With no deadlines, the existing `avg_ttl=0` remains. With deadlines, the field is omitted because no average is maintained.

INFO STATS adds the following fields.

| Field | Meaning |
| --- | --- |
| `ferrumdb_volatile_keys` | Physical records with deadlines |
| `ferrumdb_persistent_keys` | Physical count minus volatile count |
| `expired_keys` | All records removed by expiration, including immediate assignment |
| `ferrumdb_lazy_expirations` | Subset removed on a later keyed access |
| `ferrumdb_active_expirations` | Subset removed by scheduled maintenance |
| `ferrumdb_expiration_cycles` | Cycles with a nonempty index and a valid time sample, including cycles that find only future deadlines |
| `ferrumdb_expiration_clock_errors` | Cycles that skipped cleanup after an invalid time sample |
| `ferrumdb_expiration_index_entries` | Index records currently retained |
| `ferrumdb_expiration_index_key_capacity_bytes` | Retained byte capacity of the index's duplicate key buffers |

Lifetime counters saturate at `u64::MAX`. A successful nonpositive EXPIRE or PEXPIRE counts toward FerrumDB’s `expired_keys` and leaves `ferrumdb_lazy_expirations` unchanged. Redis 7.2 reports such removals as explicit deletions. A missing record contributes no removal. [Redis immediate deletion path](https://github.com/redis/redis/blob/7.2/src/expire.c#L579-L591) Metadata assignment, removal and automatic cleanup do not count as client writes or explicit deletions. A successful write after expiration counts once in addition to the expiration. DEL counts live removals. The storage-only `clear` explicitly drops all physical records and resets the volatile count without classifying deadlines.

An expiration subtracts key and payload lengths, their retained vector capacities and one volatile record. Map length supplies the physical count. Historical peak logical bytes never decrease. INFO MEMORY reports primary key and value buffers. The index key capacity counter separately sums the actual capacities of the duplicate key vectors. This excludes tree nodes, inline metadata, allocator overhead and process RSS. The primary table may retain capacity after cleanup.

## Cost of foreground operations

For comparable key sizes and normal hash distribution, ordinary operations use an expected constant number of primary map probes per touched key. Setting, changing or removing a deadline adds tree work as described above. Hashing costs O(key bytes). Insertions have amortized growth costs. Storage GET lends a reference in O(1) extra space. A network GET also copies O(value bytes). APPEND may copy the old value when it grows.

For B requested positions and H total key bytes, EXISTS, DEL, MGET and MSET cost expected O(B + H) for primary map work. MGET has O(B) result references and up to two passes, plus the bytes copied for a successful response. Deadline updates and removals add the index costs described above. Expiration uses O(1) temporary bookkeeping per command. DBSIZE and the storage snapshot are O(1) in key count.

Due keys can occupy memory until a scheduled batch or a lazy access reaches them. Deletion latency depends on batch size, interval, backlog and execution contention. When active cleanup is disabled, an unvisited record can remain indefinitely. AOF replays absolute deadlines and filters due final entries before maintenance begins. Eviction is future work. [Recovery and clock behavior](persistence.md#startup-and-recovery)


## Observed demonstration and measurement

On both Windows loopback servers, the demo inserted 1,000 expiring values and four persistent controls. It polled INFO only until the active count reached 1,000, and then checked physical counts before reading the controls.

| Measurement | Before cleanup | After cleanup |
| --- | ---: | ---: |
| DBSIZE | 1,004 | 4 |
| Active expirations | 0 | 1,000 |
| Lazy expirations | 0 | 0 |
| Index entries | 1,000 | 0 |
| Logical dataset bytes | 136,548 | 548 |
| Retained primary key and value capacity | 137,578 bytes | 548 bytes |
| Retained duplicated index keys | 8,000 bytes | 0 bytes |

The focused measurement used the release build and three fresh runs per engine and batch size, with 1,000 aligned deadlines, 128-byte values, a configured 10 ms tick and a separate PING connection. Cleanup time runs from the scheduled deadline until the observer sees all 1,000 active removals. It includes maintenance waits and observation delay. Keys per cycle uses the change in cycle count after the last snapshot showing zero removals. PING p95 is measured per run over replies to requests sent during the cleanup window. The table reports medians across three runs.

| Engine | Batch budget | Cleanup ms | Keys/s | Keys/cycle | PING p95 µs |
| --- | ---: | ---: | ---: | ---: | ---: |
| mutex | 16 | 976.80 | 1023.7 | 15.87 | 103.40 |
| mutex | 128 | 115.82 | 8633.9 | 125.00 | 115.40 |
| mutex | 512 | 23.11 | 43262.5 | 500.00 | 110.20 |
| dedicated | 16 | 635.84 | 1572.7 | 15.87 | 140.30 |
| dedicated | 128 | 76.44 | 13081.7 | 125.00 | 150.00 |
| dedicated | 512 | 13.59 | 73559.2 | 500.00 | 127.30 |

Larger batches drained this single burst in fewer cycles. The observed PING tails varied across trials. The experiment does not isolate the cost of a database lock hold or establish performance for production traffic. The index retained 8,000 bytes of duplicate key buffers during each run. Tree node and allocator memory were outside the measurement.

Run `cargo build --release`, then `python -B examples/active_expiration.py` for the demonstration or `python -B examples/active_expiration.py --measure` for the repeated measurement.

## Reproduce the checks

```powershell
cargo test --lib expiration
cargo test --lib expiration_demo -- --nocapture
$env:PROPTEST_CASES = '5000'
cargo test --lib expiration_histories_match_model -- --nocapture
Remove-Item Env:PROPTEST_CASES
cargo test --release --lib metadata_stress -- --nocapture
cargo test --release --lib active_reliability -- --nocapture
cargo test --test server_lifecycle expiration_coexists_with_atomic_tcp_reads_writes_and_recreation
```

## Phase 7E verification

The independent four-slot model ran with seed `314159`. It completed **5,000 histories and 297,562 operations**. The shortest history had one operation and the longest had 120. The model covers deadline assignment, replacement and clearing, all public expiration options, value operations, both directions of wall-clock change and bounded cleanup. After each step it checks physical entries, logical visibility, the complete ordered index, byte counts, and write, rejection, deletion and expiration counters. It inspects the stored entries without triggering expiration during verification.

The deterministic stress suite kept exactly one current index entry through 100,000 deadline replacements. Another 10,000 rounds exercised PERSIST, EXPIRE, KEEPTTL, deletion and recreation, with no retained index buffers after removal. The aligned and distributed workload reclaimed 8,192 records in 268 sampled cycles under a budget of 37. All 32 persistent controls survived. The workload issued no keyed reads against those expired fixtures.

The mixed TCP test combined GET, MGET, MSET, APPEND, deadline refresh, PERSIST and deletion/recreation while active expiration ran. With both engines, 130 due records were counted exactly once. At most one was lazily removed by the competing GET. Once the physical count fell, concurrent INCR calls returned 1 through 4 and a SET NX competition produced one winner. [Concurrency and shutdown coverage](concurrency.md#expiration-under-concurrent-traffic)

The audit found no production correctness defect in these paths. Active removal consumes the index entry before removing the primary value. The foreground removal helper updates both collections together. Both update the same accounting. Phase 8A records these effects in the database execution order. [Persistence design](persistence-design.md)

## Phase 7E focused release measurements

`python -B examples/expiration_probe.py` runs three 600 ms measurement windows per workload and engine against fresh loopback servers. Run `cargo build --release` first. The experiment reverses case and engine order in the second repetition and rotates the third workload order. Each fixture starts with one target and 4,096 background records of 128-byte values. Every request has one outstanding reply. The active workload reads a long-lived target while maintenance removes aligned background deadlines at a configured 10 ms interval and a budget of 32. The replacement workload alternates two PEXPIRE durations on the target.

| Engine | Workload | Median ops/s | Median p50 µs | Median p95 µs | Median p99 µs |
| --- | --- | ---: | ---: | ---: | ---: |
| mutex | persistent get | 12818.54 | 72.10 | 128.60 | 171.30 |
| mutex | volatile get | 13629.18 | 71.60 | 127.50 | 180.50 |
| mutex | active get | 15982.10 | 69.70 | 116.80 | 171.30 |
| mutex | replace deadline | 17210.96 | 42.20 | 113.90 | 166.20 |
| dedicated | persistent get | 19609.59 | 39.70 | 102.90 | 161.10 |
| dedicated | volatile get | 11670.25 | 86.70 | 149.50 | 197.80 |
| dedicated | active get | 20530.65 | 37.20 | 89.00 | 175.20 |
| dedicated | replace deadline | 12631.62 | 68.70 | 144.50 | 235.70 |

The persistent fixture used zero index entries and zero duplicate key-buffer bytes. The volatile and replacement fixtures retained 4,097 index entries and 49,157 bytes of index key buffers before and after their measured window. The active window had 1,216 observed removals per mutex run and 1,920 per dedicated run, with zero lazy removals. The index fell from 4,065 entries and 48,773 key-buffer bytes to 2,849 entries and 34,181 bytes on mutex, and to 2,145 entries and 25,733 bytes on dedicated. These are measured vector capacities. Tree nodes, allocator overhead and total process memory were outside the measurement.

Per-run data varied considerably. For instance, dedicated GET during maintenance ranged from 8,958 to 20,963 ops/s. The Phase 7D measurement used PING during a cleanup burst and different batches. These RTTs include Windows scheduling, TCP and Python overhead, so the two phases do not establish a performance trend or an engine ranking.
