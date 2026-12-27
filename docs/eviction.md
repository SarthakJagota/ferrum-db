# Eviction policies

When a write would push the dataset past `--maxmemory`, the policy decides how to make room.

~~~powershell
cargo run --release -- --maxmemory 64MiB --maxmemory-policy allkeys-lru
~~~

| Policy | Candidates | Victim | Tie-break |
| --- | --- | --- | --- |
| `noeviction` (default) | None | The write gets an OOM error | — |
| `allkeys-lru` | Every key | Least recently used | None needed. Access order is total |
| `allkeys-lfu` | Every key | Lowest access count | Longest in its current count |
| `volatile-ttl` | Keys with a deadline | Nearest deadline | Lowest key in byte order |

Names are ASCII case-insensitive. A policy other than `noeviction` has no effect while `maxmemory` is zero. The policy is fixed at startup. Both engines run the same storage code. The budget counts [logical key and value bytes](memory-management.md#what-the-budget-measures).

## Why the policies are exact

Redis samples a few random keys (`maxmemory-samples`, 5 by default) and keeps the best candidates in a 16-entry pool. This saves memory per key and relies on a hash table that can return random entries cheaply.

FerrumDB stores keys in the standard library's `HashMap`, which has no random access. Reaching a random entry means iterating to it, so sampling would need either a scan or a second array of keys. An index that costs about as much as that array can give the exact answer.

| Option | Victim selection | Cost | Decision |
| --- | --- | --- | --- |
| Scan the map | O(keys) | No metadata | Rejected. Blocks every client under pressure |
| Sample the map | Approximate | Needs a second key array for random access | Rejected. Similar memory for a weaker answer |
| Ordered tree by last access | O(log keys) | Tree update on every read | Rejected in favor of the next option |
| Linked lists in a slab | O(1) for LRU, up to 256 list heads for LFU | One node and key copy per key | Used for LRU and LFU |
| Existing deadline index | O(log keys) | Nothing new | Used for volatile-ttl |

The cost is memory. Under LRU or LFU each key has a node with a second copy of its key bytes. This is outside the logical budget and INFO reports it. `noeviction` and `volatile-ttl` store no nodes. An intrusive list without the key copy would need unsafe code or shared ownership of keys.

## Access index

Nodes sit in one vector and link to each other by position. The map entry stores its node's position, so a read reorders the list without a second hash lookup. Removed slots are reused, and their key buffers are freed at once. The index has exactly one node per stored key. Its slot count is bounded by the largest number of keys held at one time.

LRU uses one list. Each access moves a node to the tail and the victim is at the head.

LFU uses 256 lists, one per counter value. An access moves the node to the tail of the next list. The victim is the head of the lowest non-empty list.

### LFU counters

- **Start:** creating a key counts as its first access, so the counter starts at 1. Overwriting keeps the count and adds one.
- **Saturation:** counters are 8 bits and stop at 255. Among saturated keys the least recently used goes first.
- **Aging:** after `max(1024, 10 × keys)` accesses, every counter is halved, rounding down. A key that is no longer used falls to 0 and becomes a victim.
- **Aging cost:** halving joins lists `2n` and `2n + 1` into list `n`, which takes 256 constant-time steps for any number of keys. Nodes store the epoch of their last access and derive the halved count when read.
- **Order after aging:** the formerly lower count goes first within a joined list.

Aging depends on the number of accesses and never reads a clock. The same commands always choose the same victims.

### What counts as an access

This follows the lookup flags in the Redis 7.4 source.

| Commands | Access recorded |
| --- | --- |
| GET, MGET (each occurrence), STRLEN | Yes, for keys that exist |
| SET, MSET, APPEND, INCR family | Yes when applied |
| SET with an unmet NX condition, INCR on a non-integer | Yes. The key was looked up |
| EXPIRE, PEXPIRE, PERSIST | Yes, for keys that exist |
| EXISTS, TTL, PTTL | No |
| Any write rejected with OOM | No |

## How a write makes room

1. Validate the command, reclaim its own expired targets, and check conditions, integer parsing and the string limit. A command that stops here evicts nothing.
2. Project the final dataset size. Writes that fit, or that do not grow the dataset, proceed.
3. Reclaim up to 16 keys that are already due and check again.
4. Compare the shortfall with the total bytes of all candidates, excluding the command's own keys. These totals are maintained incrementally, so this takes constant time after the targets are visited. If the shortfall is larger, reply OOM.
5. Walk the victim order once, skipping the command's own keys, until enough bytes are selected. Any remaining due keys are taken before live ones.
6. Remove the victims, then apply the write.

**A write that fails evicts nothing.** Step 4 rejects a write that can never fit, including a value larger than the whole budget, before any live key is touched. After step 5 nothing can reject the command. Keys that had already expired may still be reclaimed by a failed write, as before.

**No loop can run forever.** Selection is one pass over a finite index. An empty key with an empty value is passed over because removing it would free nothing.

**Targets are protected.** `APPEND` to the least recently used key evicts some other key. MSET protects all of its keys, charges only the last value for a repeated key, and commits as one unit. Later writes can still evict one key of an earlier MSET.

Reads never evict. If a restart lowers the limit below the recovered data, neutral and shrinking writes also leave the data alone. The next growing write evicts the whole overage. That one command can remove many keys and hold the execution boundary while it does.

## Accounting

A victim leaves the map, the deadline index and the access index together, and its bytes leave the totals. `evicted_keys` counts live keys removed by a policy. A due key removed during eviction counts in `expired_keys`. DEL counts in `ferrumdb_successful_deletions`. Each removal is in exactly one of these.

| INFO section | Field | Meaning |
| --- | --- | --- |
| MEMORY | `maxmemory_policy` | Active policy |
| STATS | `evicted_keys` | Live keys evicted since startup |
| STATS | `ferrumdb_eviction_index_entries` | Nodes in the access index |
| STATS | `ferrumdb_eviction_index_key_capacity_bytes` | Bytes held by its key copies |

## Persistence

With AOF enabled, evictions are written as Delete effects in the same checksummed frame as the write that caused them. Recovery applies the whole frame or none of it. The journal format is unchanged.

A frame holds at most 131,072 effects and 64 MiB. If a single write evicts more than fits beside it, the extra deletions go into earlier frames. A crash between those frames can lose some victims without the write, which was never acknowledged. It cannot restore an evicted key next to the new value.

Snapshots and compaction contain only surviving keys. Access history is not persisted. After a restart existing keys are indexed in byte order as if each had been used once. Building this index sorts the recovered keys once at startup.

## Differences from Redis

| Topic | Redis | FerrumDB |
| --- | --- | --- |
| Policies | Also random, LRM and volatile LRU/LFU variants | The four listed above |
| Victim choice | Approximate, from random samples | Exact |
| LFU counter | Probabilistic and logarithmic, starts at 5 | Adds one per access, starts at 1 |
| LFU saturation | Around one million accesses by default | 255 accesses between agings |
| LFU decay | Minus one per idle minute by default | Halved after a number of accesses |
| When it runs | Before a command, if memory is already over the limit | During the write, from its projected size |
| Overshoot | A write can end above the limit | An accepted growing write ends within the limit |
| Oversized write | Can evict keys and then be stored above the limit | Rejected and evicts nothing |
| Large evictions | Time-limited, then continued in the background | Finished inside the command |
| Memory measured | Allocator usage, less some buffers | Logical key and value bytes |
| Configuration | Changeable with CONFIG SET, tunable samples and LFU factors | Startup option, fixed constants |

Sources: [Redis key eviction](https://redis.io/docs/latest/develop/reference/eviction/) and [`evict.c`](https://github.com/redis/redis/blob/7.4/src/evict.c), [`db.c`](https://github.com/redis/redis/blob/7.4/src/db.c) from Redis 7.4. No Redis server was run for a side-by-side comparison.

## Caching demonstration

[`cache_workload.py`](../examples/cache_workload.py) runs a cache-aside loop over RESP2: GET a key, and on a miss SET it with a fixed deadline. It fails if the engines disagree on any count, if the dataset ever exceeds the budget or if a key expires.

~~~powershell
cargo build --release
python -B examples/cache_workload.py
python -B examples/cache_workload.py --workload zipf --policy allkeys-lru --cached 200 --exponent 1.2
~~~

`--help` lists the options for key count, requests, value size, seed and engine.

### Small trace

`AABACBADAEAFABGA` with room for four entries:

| Policy | Hits | Misses | Hit rate | Evicted | Rejected SETs | Accounted bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| noeviction | 9 | 7 | 56.25% | 0 | 3 | 8 |
| allkeys-lru | 8 | 8 | 50.00% | 4 | 0 | 8 |
| allkeys-lfu | 9 | 7 | 56.25% | 3 | 0 | 8 |
| volatile-ttl | 5 | 11 | 31.25% | 7 | 0 | 8 |

LRU evicts B when F arrives, since B was idle. LFU keeps B, which had been used twice, and so hits when B returns. `noeviction` does well here only because A and B arrived first.

### Larger traces

10,000 requests, seed 9, Zipf exponent 1.0 over 1,000 keys, 100-byte values, and an 11,000-byte budget that holds 100 entries. `scan` inserts bursts of keys used once. `shift` replaces all the popular keys halfway through.

| Workload | Policy | Hit rate | Evicted | Rejected SETs | Accounted bytes |
| --- | --- | ---: | ---: | ---: | ---: |
| zipf | noeviction | 60.50% | 0 | 3,850 | 11,000 |
| zipf | allkeys-lru | 57.59% | 4,141 | 0 | 11,000 |
| zipf | allkeys-lfu | 64.55% | 3,445 | 0 | 11,000 |
| zipf | volatile-ttl | 16.24% | 8,276 | 0 | 11,000 |
| scan | noeviction | 45.62% | 0 | 5,338 | 11,000 |
| scan | allkeys-lru | 41.15% | 5,785 | 0 | 11,000 |
| scan | allkeys-lfu | 47.70% | 5,130 | 0 | 11,000 |
| scan | volatile-ttl | 7.97% | 9,103 | 0 | 11,000 |
| shift | noeviction | 30.09% | 0 | 6,891 | 11,000 |
| shift | allkeys-lru | 57.41% | 4,159 | 0 | 11,000 |
| shift | allkeys-lfu | 61.61% | 3,739 | 0 | 11,000 |
| shift | volatile-ttl | 14.07% | 8,493 | 0 | 11,000 |

Both engines gave identical counts, and a separate Python simulation of each policy matched every hit and eviction count. Peak usage was also 11,000 bytes.

Read these as properties of the traces:

- Popularity is fixed within each phase, which favors LFU. A workload with short-lived interest can favor LRU.
- `noeviction` freezes the first 100 keys. That works while popularity is stable and fails on `shift`.
- The deadlines here are unrelated to popularity, so `volatile-ttl` evicts useful keys. It suits applications whose TTLs reflect how long data stays useful.

## Cost

In-process release timings on Windows, 32-byte values, 200,000 operations per sample. Each cell is the range of two runs, each the median of five samples. The evicting SET includes creating the entry, both indexes and one eviction.

| Policy | Keys | GET ns | Evicting SET ns | Impossible SET ns |
| --- | ---: | ---: | ---: | ---: |
| noeviction | 1,000 | 132–188 | — | 35–46 |
| noeviction | 100,000 | 853–859 | — | 35–73 |
| allkeys-lru | 1,000 | 146–162 | 1,908–3,325 | 34–52 |
| allkeys-lru | 100,000 | 1,073–1,157 | 5,602–6,857 | 36–39 |
| allkeys-lfu | 1,000 | 141–152 | 1,492–2,314 | 35–36 |
| allkeys-lfu | 100,000 | 210–285 | 1,785–1,955 | 34–38 |
| volatile-ttl | 1,000 | 114–135 | 1,116–1,418 | 33–42 |
| volatile-ttl | 100,000 | 138–312 | 1,807–2,532 | 34–40 |

The dataset grew 100 times while an evicting SET slowed by at most about three times, so selection is not scanning keys. Rejecting an impossible write costs the same at every size. The machine was noisy, and the policies ran one after another with different surviving keys, so these numbers do not rank the policies.

~~~powershell
cargo test --release --lib eviction_cost -- --ignored --nocapture
~~~

An alternating before-and-after run of the GET and overwrite benchmarks with no budget gave overlapping ranges, for example 264–525 ns before and 289–726 ns after for `A_basic/overwrite/10000`. It showed no clear regression, but a small one could be hidden in that noise.

## Verification

- A reference model that sorts all keys predicts every reply, eviction, count and index order. It matched 5,000 histories with seed `9022026`, containing 307,048 operations and 20,272 evictions.
- Unit tests cover list links, saturation, aging, ties, protected targets, impossible writes, due keys, binary and empty keys, cleanup on every removal path and 20,000 insertions with bounded metadata.
- Server tests cover six concurrent writers on each engine, recovery after replay, compaction and snapshot restore, a journal cut at every byte of an eviction frame, an eviction too large for one frame, and a failed sync.

~~~powershell
cargo test --lib eviction_histories_match_a_sorting_model -- --nocapture
~~~

## Limitations

- The index and its key copies are outside the budget. Many tiny keys can use far more memory than `maxmemory`.
- One large write can evict many keys while other clients wait.
- Policies, aging and saturation cannot be tuned, and there is no command to inspect a key's count or idle time.
- LFU can evict a new key before it builds up a count, for example when a long scan competes with the current working set.
- Access history is lost on restart.
