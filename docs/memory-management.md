# Dataset memory management

FerrumDB defaults to unlimited dataset memory. Set a logical budget on either execution engine. This page describes the budget and the default `noeviction` policy. [Eviction policies](eviction.md) covers `allkeys-lru`, `allkeys-lfu` and `volatile-ttl`.

~~~powershell
cargo run --release -- --maxmemory 64MiB --maxmemory-policy noeviction
~~~

Sizes are unsigned decimal integers with an optional case-insensitive suffix. Unitless values and `B` are bytes. `KiB`, `MiB`, and `GiB` multiply by powers of 1024. The aliases `kb`, `mb`, and `gb` use the same binary multipliers. Zero disables enforcement. Configuration rejects signs, fractions, unsupported suffixes, overflow and unknown policies.

## What the budget measures

```text
accounted bytes = Σ (stored key byte length + stored value byte length)
available bytes = max(0, maxmemory - accounted bytes), or 0 when unlimited
over budget     = maxmemory > 0 and accounted bytes > maxmemory
```

Each physical entry contributes one key and one value, including due entries that have yet to be reclaimed. Empty strings contribute zero value bytes. Binary bytes have the same cost as text. The projection uses existing constant-time storage totals.

The logical measure is stable across allocator behavior, replay, and spare vector capacity. A capacity-based budget would capture retained slack from APPEND and reused buffers. It would also need to predict or allocate new capacity before applying each mutation, account for which key allocation survives an overwrite, and still exclude map and allocator overhead. FerrumDB reports retained key and value capacities alongside logical size so both measurements are visible.

Expiration metadata, the deadline index's duplicate key buffers, map allocations, allocator overhead, connection and protocol buffers, temporary request and reply bytes, journal frames, snapshots and OS cache are outside the logical budget. Deadline index capacity is reported separately in INFO STATS. An empty key and empty value can occupy a map slot with zero accounted bytes. The configured budget does not bound process RSS or protect every allocation from OS-level exhaustion.

## Mutation admission

The mutex guard or dedicated database owner holds the same execution boundary for validation, projection, mutation and persistence. SET conditions and expiration options, the APPEND string limit, and integer parsing and overflow are evaluated before memory admission. A planned replacement subtracts the old value length and adds the new value length. It charges the key only when creating a physical entry. The existing 16 MiB stored string limit is independent.

For MSET, a temporary set of borrowed key slices identifies the last occurrence of each binary key. The checked projection uses each final value once and subtracts each old value once. On acceptance, pairs still apply in original order and produce one atomic command batch. The logical peak is observed after the command. Input buffers, that temporary set, and intermediate writes can occupy memory while the command runs. On rejection, no live target is changed and no successful MSET frame is appended.

A write fits when its final usage is within the configured budget, or when it does not grow the current dataset. Equality with the limit succeeds. Reads and deletions continue while over budget, as do overwrites and arithmetic that keep usage unchanged or shrink it. EXPIRE, PEXPIRE and PERSIST can change metadata without changing the logical budget. An accepted past-due SET can delete a key immediately without storing its proposed value. Failed conditional writes and invalid commands preserve their normal responses and do not count as memory rejections.

If admission still fails, the reply is `-OOM command not allowed when used memory > 'maxmemory'.` followed by CRLF. The memory-rejection counter grows once for the command. FerrumDB never evicts live keys under `noeviction`. The other policies use the same projection and [select victims](eviction.md#how-a-write-makes-room) only after every other check has passed.

## Expiration and persistence

Targeted lazy expiration runs at the operation's timestamp as usual. If the projection then fails, the owner can reclaim up to 16 already-due keys from the existing deadline index and retry the projection at the same timestamp. The AOF frame limit can trim the batch further. Ordinary active expiration is independent. A failed wall-clock observation gives no timestamp for pressure cleanup.

Pressure cleanup is an independent effect even if the write still receives OOM. With AOF enabled it is written as a separate frame before the command frame, leaving the command its original frame budget. Targeted lazy deletions can still appear in the command frame. A rejected write emits no Put for its proposed value. The configured durability policy applies before the response, and a persistence failure still closes the execution gate.

AOF replay and explicit snapshot restoration load their live data intact before installing the configured budget. This allows recovery even after the operator lowers the budget. Over-budget status remains visible until deletion, expiration or a shrinking write frees space. Snapshot creation and compaction can still run. AOF startup expiration and absolute deadline replay keep their existing semantics. [Persistence guarantees](persistence.md)

## INFO fields

| Section | Field | Meaning |
| --- | --- | --- |
| MEMORY | `maxmemory` | Configured logical byte limit, with zero for unlimited |
| MEMORY | `maxmemory_policy` | `noeviction`, `allkeys-lru`, `allkeys-lfu` or `volatile-ttl` |
| MEMORY | `ferrumdb_accounted_memory_bytes` | Current key and value lengths, also reported as dataset bytes |
| MEMORY | `ferrumdb_available_memory_bytes` | Saturating headroom, with zero for unlimited |
| MEMORY | `ferrumdb_memory_over_budget` | 1 if current usage exceeds an enabled budget, otherwise 0 |
| MEMORY and STATS | `ferrumdb_memory_rejections` | Rejected writes in this process, excluding validation failures and failed conditions |
| STATS | `ferrumdb_memory_pressure_expirations` | Already-due keys removed during admission, counted separately from lazy and scheduled cleanup |

## Verification and reproduction

The reference-model test runs 5,000 histories with seed `9012026` and budgets from 0 through 80 bytes. It compares replies, physical values and deadlines, index membership and retained capacity totals after each operation, including time advancement and rewind. The measured run executed 304,772 operations, including 36,204 memory rejections and 855 pressure expirations.

~~~powershell
cargo test --lib memory_budget_histories_match_expiration_model -- --nocapture
cargo build --release
python -B examples/memory_budget.py
python -B examples/memory_budget.py --measure
~~~

### Observed demonstration

Both engines reached 22 of 24 bytes. The next SET returned OOM and GET confirmed that its key was absent. DEL freed space and the same SET then succeeded. A short-lived key filled the dataset to 24 bytes. Active expiration reduced it to 16 bytes, and a subsequent SET succeeded. The rejection counter stayed at one.

### Release measurements

Windows loopback, mutex engine, one client, 128-byte values, persistence and scheduled expiration disabled. Each setting ran three trials with ten warmup requests per operation and approximately one second each for GET and SET. The observed windows were 1.0000–1.0002 seconds. All modes issue the same GET and SET requests. The enabled mode allows 512 bytes. The rejecting mode has a 131-byte limit and begins with the GET fixture filling it. Its SET throughput counts error replies.

| Mode | GET/s | GET p50 µs | GET p99 µs | SET/s | SET p50 µs | SET p99 µs | Rejected SETs | Final accounted bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| unlimited | 21839.18 | 34.20 | 160.40 | 19232.67 | 37.20 | 173.50 | 0 | 262 |
| enabled | 19494.09 | 36.00 | 178.90 | 17722.63 | 39.20 | 193.80 | 0 | 262 |
| rejecting | 20358.58 | 36.40 | 166.30 | 16777.98 | 41.00 | 188.20 | 16778 | 131 |

Columns report the median across trials. Enabled SET ranged from 12,355.93 to 20,449.67 requests/s. GET also varied despite having no memory-admission check. The loopback results include client and OS scheduling and do not isolate the cost of the projection itself.
