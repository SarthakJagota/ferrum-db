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

## Representation and trade-offs

The [store](../src/storage.rs) owns one `HashMap<Vec<u8>, Entry>`. An entry owns a `Value::String(Vec<u8>)` and an `Option<NonZeroU64>` holding absolute Unix milliseconds. A persistent key has `None`. A volatile key has one future deadline at assignment. Zero is due at every valid clock reading, so it never needs to be stored. Rust uses the nonzero type's unused zero representation for `None`. The field occupies eight bytes in either state. This describes the field, not total table cost or RSS. Bucket slack, padding and allocator overhead vary.

| Decision | Inline field (chosen) | Separate deadline map |
| --- | --- | --- |
| Persistent keys | Eight-byte field per entry | No per-key deadline field |
| Volatile keys | Same field, no second allocation | Timestamp, another map slot and a duplicated key or shared ownership |
| Lookups | Each probe sees value and deadline together | A metadata probe and a value probe for live reads, possibly more for removal |
| Mutations and accounting | Drop a single entry and update the same counters | Keep two maps consistent on every removal, replacement, failure and clear. Account for extra buffers |
| Active cleanup | Sampling the whole table can be inefficient for sparse deadlines | Can sample just the volatile population |
| Persistence and eviction | Serialize the pair together and discard the deadline with its value | Join metadata to values and remove both during eviction |

Most current workloads have only persistent keys. The inline design accepts a fixed space cost to avoid synchronization between two collections, repeated key storage and stale deadline records. Ordinary keyed commands skip the clock and the extra expiration probe when the volatile count is zero. Public expiration commands take their own clock sample. With any deadlines present, some paths use separate probes to finish mutable cleanup before returning a reference or opening a map entry.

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

Lifetime counters saturate at `u64::MAX`. A successful nonpositive EXPIRE or PEXPIRE counts toward FerrumDB’s `expired_keys` and leaves `ferrumdb_lazy_expirations` unchanged. Redis 7.2 reports such removals as explicit deletions. A missing record contributes no removal. [Redis immediate deletion path](https://github.com/redis/redis/blob/7.2/src/expire.c#L579-L591) Metadata assignment, removal and automatic cleanup do not count as client writes or explicit deletions. A successful write after expiration counts once in addition to the expiration. DEL counts live removals. The storage-only `clear` explicitly drops all physical records and resets the volatile count without classifying deadlines.

An expiration subtracts key and payload lengths, their retained vector capacities and one volatile record. Map length supplies the physical count. Historical peak logical bytes never decrease. INFO MEMORY measures the same buffers as before and excludes inline metadata, table buckets and allocator overhead. The table may retain capacity after cleanup.

## Cost and next steps

For comparable key sizes and normal hash distribution, assignment, replacement, removal, lookup, lazy cleanup, GET, SET and single-key DEL or EXISTS use an expected constant number of map probes. Hashing costs O(key bytes). Insertions have amortized growth costs. Storage GET lends a reference in O(1) extra space. A network GET also copies O(value bytes). APPEND may copy the old value when it grows.

For B requested positions and H total key bytes, EXISTS, DEL, MGET and MSET cost expected O(B + H) for map work. MGET has O(B) result references and up to two passes, plus the bytes copied for a successful response. The expiration logic itself uses O(1) temporary space per command and one fixed field per physical entry. Replacing a deadline creates no backlog. DBSIZE and the storage snapshot are O(1) in key count.

Unvisited values can occupy memory indefinitely. A future active cleaner could process a bounded sample under the same execution boundary, recheck the current deadline and reuse removal accounting. A volatile-only index may be worth measuring if deadlines are sparse. Any scheduled work would need to verify a replacement's current deadline before deleting it. No background cleaner, eviction or persistence runs in this phase.

## Reproduce the checks

```powershell
cargo test --lib expiration
cargo test --lib expiration_demo -- --nocapture
$env:PROPTEST_CASES = '2000'
cargo test --lib expiration_histories_match_model
Remove-Item Env:PROPTEST_CASES
```

The property test uses seed 314159, an independent four-slot model and up to 80 operations per history. It checks values, deadlines, counters and physical bytes after each step. The worker test seeds the store internally and races independent sessions through each real execution path. The redis-py interoperability script exercises all five public commands on both engines.
