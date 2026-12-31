# Storage architecture

The store is one hash map from binary keys to string values, owned by a single `Store`. It has no locks and no knowledge of sockets or RESP2. The [execution engine](execution-engines.md) decides which thread may use it.

| Part | Structure | Details |
| --- | --- | --- |
| Records | `HashMap` of key bytes to value and optional deadline | [Design](architecture.md#phase-4a-in-memory-storage) |
| Deadlines | Ordered map of deadline to a set of keys | [Expiration](expiration.md) |
| LRU and LFU order | Linked lists in a slab, one node per key | [Eviction](eviction.md#access-index) |
| Byte totals and counters | Updated with every mutation, read in constant time | [Accounting](architecture.md#phase-4c-memory-accounting) |
| Persistence effects | Each mutation reports what it applied, for the journal | [Integration design](persistence-design.md) |

The rest of this page shows the store as a Rust library, separate from the server.

## Use the storage library

`ferrumdb::storage` owns its data independently of TCP connections and RESP2 frames. Keys are case-sensitive byte sequences. `Value::String` holds arbitrary bytes, including empty data, NUL, CRLF and invalid UTF-8.

```rust
use ferrumdb::storage::{Store, Value};

fn main() {
    let mut store = Store::new();
    let key = b"\0\xff\r\n";
    let bytes = b"\x80\0data";
    assert_eq!(store.set(key.to_vec(), Value::String(bytes.to_vec())), None);
    assert_eq!(store.get(key), Some(&Value::String(bytes.to_vec())));

    let old = store.set(key.to_vec(), Value::String(Vec::new()));
    assert_eq!(old, Some(Value::String(bytes.to_vec())));
    assert_eq!(store.len(), 1);
    assert_eq!(store.delete(key), Some(Value::String(Vec::new())));
    assert_eq!(store.get(key), None);
}
```

`set` takes ownership of the key and value. A new key returns `None`. Replacing a value returns the old one without increasing `len()`. `get` borrows a value from the store. `delete` transfers the removed value to the caller. A missing key returns `None` even when other keys hold empty strings. `contains_key` checks membership, `is_empty` checks for zero keys and `clear` drops all entries while retaining map capacity.

Lookups hash the key bytes, so longer keys cost more to process. The [storage design](architecture.md#phase-4a-in-memory-storage) explains collisions, resizing, memory use and the independent reference model. Keyed reads require `&mut Store` for lazy removal. The standalone store has no configured memory limit or eviction. The server owns the optional AOF.

## Extended storage operations

These methods are available through `ferrumdb::storage::Store`. The [command table](commands.md#supported-commands) lists the subset available over TCP. The Redis links describe the command semantics that guide the library.

| Methods | Behavior |
| --- | --- |
| `set_if_absent`, `set_if_present` | [SET NX and XX](https://redis.io/docs/latest/commands/set/) return whether the write was applied. Failed conditions preserve the key's state. |
| `mget`, `mset` | [MGET](https://redis.io/docs/latest/commands/mget/) returns borrowed values in request order with duplicates and `None` for misses. [MSET](https://redis.io/docs/latest/commands/mset/) consumes complete pairs in order. The final pair for a key wins. |
| `exists`, `delete_many` | [EXISTS](https://redis.io/docs/latest/commands/exists/) counts every occurrence of a present key. [DEL](https://redis.io/docs/latest/commands/del/) counts each removed key once. |
| `incr`, `decr`, `incr_by`, `decr_by` | [Signed counters](https://redis.io/docs/latest/commands/incr/) start at zero if missing. Checked arithmetic returns the result and stores its decimal bytes. |
| `append`, `strlen` | [APPEND](https://redis.io/docs/latest/commands/append/) adds arbitrary bytes and returns the new length. [STRLEN](https://redis.io/docs/latest/commands/strlen/) counts bytes, with zero for missing and empty strings. |

Integers must be `0` or decimal ASCII digits starting with 1–9, optionally preceded by a minus sign, within `i64` range. The store rejects `+1`, `01`, `-0`, whitespace and binary junk. `InvalidInteger`, `IntegerOverflow` and `LengthOverflow` leave logical contents unchanged. See [ownership, costs and operation guarantees](architecture.md#phase-4b-extended-storage).

```rust
use ferrumdb::storage::{StorageError, Store, Value};

fn main() -> Result<(), StorageError> {
    let mut store = Store::new();
    let key = b"n".to_vec();
    assert!(store.set_if_absent(key.clone(), Value::String(b"7".to_vec())));
    assert!(store.set_if_present(key.clone(), Value::String(b"8".to_vec())));
    assert_eq!(store.incr(key.clone())?, 9);
    assert_eq!(store.decr(key.clone())?, 8);
    assert_eq!(store.incr_by(key.clone(), -2)?, 6);
    assert_eq!(store.decr_by(key.clone(), 6)?, 0);

    store.mset(vec![(b"x".to_vec(), Value::String(Vec::new()))]);
    assert_eq!(store.append(b"x".to_vec(), vec![0, 255])?, 2);
    assert_eq!(store.strlen(b"x"), 2);
    let keys: &[&[u8]] = &[b"n", b"x", b"missing", b"n"];
    let replies = store.mget(keys);
    assert_eq!(replies[0], Some(&Value::String(b"0".to_vec())));
    assert_eq!(replies[2], None);
    assert_eq!(replies[3], replies[0]);
    assert_eq!(store.exists(keys), 3);
    assert_eq!(store.delete_many(keys), 2);
    Ok(())
}
```

## Storage statistics

Each `Store` maintains its own byte totals, logical peak and mutation counters. `Store::stats()` returns a detached `StorageStats` snapshot in O(1) time. It reads the map's current length and capacity without scanning entries, allocating memory or copying any payloads.

```rust
use ferrumdb::storage::{Store, StorageStats, Value};

fn main() {
    let mut store = Store::new();
    store.set(b"key".to_vec(), Value::String(b"data".to_vec()));
    let before: StorageStats = store.stats();
    store.clear();
    assert_eq!(before.dataset_bytes(), 7);
    assert_eq!(store.stats().dataset_bytes(), 0);
    assert_eq!(store.stats().peak_dataset_bytes, 7);
    assert_eq!(store.stats().successful_deletions, 1);
}
```

| Snapshot fields and methods | What they measure |
| --- | --- |
| `key_count`, `map_capacity` | Distinct keys and current map capacity, both in entries. |
| `key_bytes`, `value_bytes`, `dataset_bytes()` | Stored key lengths, payload lengths and their sum in bytes. |
| `key_capacity_bytes`, `value_capacity_bytes`, `buffer_capacity_bytes()` | Actual stored vector capacities and their sum in bytes. |
| `spare_capacity_bytes()` | Combined buffer capacity minus logical bytes. |
| `peak_dataset_bytes` | Largest logical size after a completed public operation, including only the final state of each `mset`. |
| `successful_writes`, `successful_deletions` | Applied key writes and explicit removals. Identical overwrites, empty appends and every `mset` pair count as writes. `clear` counts each removed key. |
| `rejected_conditional_writes`, `failed_mutations` | Unmet NX/XX conditions and returned mutation errors, counted separately. |

Run `cargo run --example storage_stats` to see how replacement, append, conditional rejection, counter updates, deletion and clear affect the totals. A keyed read may update expiration and byte counts. `volatile_keys` includes all stored deadlines. `persistent_keys()` counts the rest. `expired_keys` includes immediate and lazy removals and `lazy_expirations` counts the latter. Lifetime counters saturate at `u64::MAX`. Clearing drops the stored buffers while preserving historical metrics and may leave map capacity available for reuse.

Logical bytes and retained capacities describe different parts of memory usage. Capacity fields exclude map buckets, allocator metadata, fragmentation, stack space and values returned to the caller. `INFO MEMORY` reports the logical budget and retained capacities separately. [Accounting and verification](architecture.md#phase-4c-memory-accounting)
