# Lazy key expiration

Phase 7A adds an internal expiration engine. All 16 existing commands use the same store. Clients cannot assign or query deadlines yet. Public expiration commands and SET time options remain unsupported. Run the internal demonstration with `cargo test --lib expiration_demo -- --nocapture`.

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

Most current workloads have only persistent keys. The inline design accepts a fixed space cost to avoid synchronization between two collections, repeated key storage and stale deadline records. The implementation skips the clock and the extra expiration probe entirely when the volatile count is zero. With any deadlines present, some paths use separate probes to finish mutable cleanup before returning a reference or opening a map entry.

## Clock and execution boundary

The [clock and metadata API](../src/storage/expiration.rs) are crate-private. `set_expiry` takes `Expiry::At(ms)`, `After(ms)` or `Remove`. `lifetime` reports `Missing`, `Persistent` or `Volatile { deadline_ms, remaining_ms }`. An already expired record is reclaimed before reporting absence. An immediate deadline on a present record removes it synchronously. Removing an existing deadline leaves the value intact. There are no Redis integer sentinels in storage.

Production uses `SystemTime::now().duration_since(UNIX_EPOCH)`. Conversion truncates sub-millisecond fractions and checks that the millisecond count fits in `u64`. Relative deadlines use `checked_add` before mutation. A pre-epoch clock returns `BeforeEpoch`. Conversion or relative overflow returns `Overflow`. The metadata API propagates errors. Ordinary infallible lookups skip time-based cleanup on a failed clock sample. This may temporarily expose a due value or allow an explicit write to replace it. A clock failure cannot turn into a sweep of all keys. A valid forward adjustment can make many records due. A backward adjustment can delay expiration or make an unvisited record accessible again. Deleted records never reappear.

Absolute timestamps can survive restarts. A future snapshot or log should save absolute deadlines alongside values, discard records due at load time and preserve any still-future timestamp. Replaying a relative duration from restart would extend its lifetime. Monotonic `Instant` remains appropriate for uptime, socket timeouts, drain deadlines and elapsed benchmark durations. It has no portable Unix origin.

The production clock has no dynamic dispatch. Test builds also allow a per-store atomic millisecond counter. Tests can advance it explicitly or make it tick on each observation. No timer threads or sleeps are involved.

The default engine holds the server mutex when a storage method begins. The dedicated owner executes that same method after dequeue. Arguments are validated before applying a batch. Every keyed storage operation that needs time takes **one** sample and passes it through all keys. No timestamp travels in the queue. Separate pipelined commands can have different timestamps. No other command can observe cleanup halfway through a mutation.

## Lookup lifecycle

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

Expired means `now_ms >= deadline_ms`. For a key due at 1010, a read at 1009 succeeds and a read at 1010 reclaims it. At 1011 there is no record left to charge again. A later SET creates an independent record.

Keyed reads now need `&mut Store` because they can free buffers. A temporary shared map lookup ends after testing the deadline. `remove_entry` then transfers the stored key and entry to the cleanup path, including the actual retained capacities. GET borrows the surviving value. Rust prevents another mutation while that reference is in use. MGET completes all removals before collecting references in input order. The command handler checks the response budget before copying payloads into owned reply frames. The borrow ends before encoding or socket I/O.

## Command behavior

| Command | Effect |
| --- | --- |
| GET, STRLEN | Due values yield null or zero. Live strings retain their exact bytes. |
| EXISTS, MGET | Each live occurrence counts or returns a value, including duplicates. Due keys give zero contributions or ordered nulls. |
| SET, SET NX, SET XX | A due record is absent for the condition. Success creates a persistent record. Rejection preserves a live deadline. |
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

Lifetime counters saturate at `u64::MAX`. An immediate deadline on a missing record counts nothing. Metadata assignment, removal and automatic cleanup do not count as client writes or explicit deletions. A successful write after expiration counts once in addition to the expiration. DEL counts live removals. The storage-only `clear` explicitly drops all physical records and resets the volatile count without classifying deadlines.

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

The property test uses seed 314159, an independent four-slot model and up to 80 operations per history. It checks values, deadlines, counters and physical bytes after each step. The worker test seeds the store internally and races independent sessions through each real execution path. Public expiration interoperability awaits a command interface.
