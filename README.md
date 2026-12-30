# FerrumDB

[![CI](https://github.com/SarthakJagota/ferrum-db/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/SarthakJagota/ferrum-db/actions/workflows/ci.yml)

FerrumDB is a Rust systems engineering project to build a high-performance, Redis-compatible, in-memory key-value database from scratch.

It supports 23 RESP2 commands, key expiration, an append-only journal, snapshots, and memory budgets with four eviction policies. [Installation and Docker](docs/deployment.md) · [Memory management](docs/memory-management.md) · [Eviction](docs/eviction.md) · [Development status](docs/development-status.md)

[Connection limits, timeouts and graceful shutdown](docs/server-lifecycle.md) work the same on [both execution engines](docs/execution-engines.md). The mutex remains the default. The dedicated owner is experimental. The server listens on `127.0.0.1:6380` by default. Each server instance owns one database. Data survives client disconnects. A server with AOF enabled recovers recorded state on restart.

## How concurrent clients share data

The listener gives each socket to one worker thread. Each worker reads, decodes, encodes and writes independently. By default workers take turns executing **one complete command** under a mutex. The experimental engine sends each command to one database thread through a bounded queue. Both paths finish execution before writing to the socket. An idle connection leaves the database available to other workers.

A client that receives `+OK` from SET can tell another client to GET that key. The reader sees that write unless another command changes the key first. Replies stay in request order on each connection. Other clients can run between commands in a pipeline. See the [concurrency guide](docs/concurrency.md) for the lock scope, worker lifetime, failure handling and a lost-update example.

## Supported commands

Send a nonempty RESP2 array of bulk strings. Names are ASCII case-insensitive. Keys are byte-for-byte case-sensitive. Keys, values and messages can be empty or contain arbitrary bytes, including NUL, CRLF and invalid UTF-8. The examples below show logical commands and escaped wire replies, starting with an empty database.

| Command | Example | Exact reply |
| --- | --- | --- |
| [PING](https://redis.io/docs/latest/commands/ping/) | `PING` | `+PONG\r\n` |
| PING with one message | `PING hello` | `$5\r\nhello\r\n` |
| [ECHO](https://redis.io/docs/latest/commands/echo/) | `ECHO hello` | `$5\r\nhello\r\n` |
| [SET](https://redis.io/docs/latest/commands/set/) inserts or replaces | `SET user Sarthak` | `+OK\r\n` |
| [GET](https://redis.io/docs/latest/commands/get/) reads the stored bytes | `GET user` | `$7\r\nSarthak\r\n` |
| [EXISTS](https://redis.io/docs/latest/commands/exists/) counts each present occurrence | `EXISTS user user missing` | `:2\r\n` |
| [DEL](https://redis.io/docs/latest/commands/del/) counts actual removals | `DEL user user missing` | `:1\r\n` |
| GET after deletion | `GET user` | `$-1\r\n` |
| SET if absent | `SET user Ada NX` | `+OK\r\n` |
| SET if present | `SET user Lin XX` | `+OK\r\n` |
| SET when the condition fails | `SET user Amy NX` | `$-1\r\n` |
| [MSET](https://redis.io/docs/latest/commands/mset/) writes complete pairs | `MSET a 1 b 2 a 3` | `+OK\r\n` |
| [MGET](https://redis.io/docs/latest/commands/mget/) reads in request order | `MGET a missing b a` | `*4\r\n$1\r\n3\r\n$-1\r\n$1\r\n2\r\n$1\r\n3\r\n` |
| [INCR](https://redis.io/docs/latest/commands/incr/) `key` | `INCR counter` | `:1\r\n` |
| [DECR](https://redis.io/docs/latest/commands/decr/) `key` | `DECR counter` | `:0\r\n` |
| [INCRBY](https://redis.io/docs/latest/commands/incrby/) `key increment` | `INCRBY counter -5` | `:-5\r\n` |
| [DECRBY](https://redis.io/docs/latest/commands/decrby/) `key decrement` | `DECRBY counter -7` | `:2\r\n` |
| GET after arithmetic | `GET counter` | `$1\r\n2\r\n` |
| MGET after arithmetic | `MGET counter missing` | `*2\r\n$1\r\n2\r\n$-1\r\n` |
| [APPEND](https://redis.io/docs/latest/commands/append/) `key value` | `APPEND language Rust` | `:4\r\n` |
| [STRLEN](https://redis.io/docs/latest/commands/strlen/) `key` | `STRLEN language` | `:4\r\n` |
| [DBSIZE](https://redis.io/docs/latest/commands/dbsize/) | `DBSIZE` | `:5\r\n` |
| [INFO](https://redis.io/docs/latest/commands/info/) `[section ...]` | `INFO KEYSPACE` | `$44\r\n# Keyspace\r\ndb0:keys=5,expires=0,avg_ttl=0\r\n\r\n` |

An empty stored value produces `$0\r\n\r\n` and a missing key produces `$-1\r\n` on GET or in an MGET position. DEL, EXISTS and MGET each require at least one key.

- `SET key value [NX | XX] [EX seconds | PX milliseconds | EXAT unix-seconds | PXAT unix-milliseconds | KEEPTTL]` accepts one condition and one expiration option in either order. Options are ASCII case-insensitive. A failed condition returns null and preserves a live value and its deadline. Duplicate or conflicting options, missing option operands, and unknown options produce a syntax error. The literal value in `SET k NX` is still the bytes `NX`.
- `MSET key value [key value ...]` validates the entire batch before one exclusive store call. Later pairs win for repeated keys. Every pair counts as a write and the logical peak uses the completed state. No other command can observe an intermediate state. Data remains volatile.
- `MGET key [key ...]` preserves every position, including repeats. FerrumDB caps each **encoded MGET reply at 32 MiB**, independently of the input frame limit. The server checks borrowed lengths and all RESP2 framing before copying payloads. Excess yields only `-ERR response exceeds configured limit\r\n` and the connection stays open. This local policy limits wire bytes. Stored data, response frames and network buffers can coexist in memory.

### Key expiration

| Command | Result |
| --- | --- |
| `EXPIRE key seconds [options]` | `1` if applied, `0` if the key is missing or a condition fails |
| `PEXPIRE key milliseconds [options]` | Same behavior with millisecond input |
| `TTL key` | Remaining seconds rounded to the nearest second, with half-seconds rounded up |
| `PTTL key` | Remaining milliseconds |
| `PERSIST key` | `1` if a live deadline was removed, `0` otherwise |

TTL and PTTL return `-2` for missing or expired keys and `-1` for persistent keys. EXPIRE and PEXPIRE accept `NX`, `XX`, `GT` and `LT`. `XX` can be combined with `GT` or `LT`. A permitted duration of zero or less deletes the key immediately. Ordinary SET clears the deadline. APPEND and arithmetic preserve it on a live key.

SET accepts positive signed 64-bit integers for relative lifetimes and absolute Unix timestamps. It validates the conversion and deadline before changing the record. `KEEPTTL` preserves a live deadline and creates a persistent key if no key exists. An accepted positive absolute deadline at or before the current time returns `OK` and leaves the key absent.

Run `cargo run` and open a second terminal for `python -B examples/expiration.py`. The demo sets a session with `EX 60`, updates its value with `KEEPTTL`, clears the deadline with plain SET, and exercises `PX`, `EXAT` and `PXAT` over RESP2.

### Active expiration

The server checks the earliest indexed deadlines every 100 ms by default and removes at most 128 keys per cycle. Use `--expiry-interval-ms MS` to change the interval. Set it to zero for lazy expiration alone. `--expiry-batch-size COUNT` accepts 1 through 65,536. DBSIZE and INFO KEYSPACE count physical records, so due keys can remain visible in those counts until cleanup.

Run `cargo build --release` and `python -B examples/active_expiration.py` to observe 1,000 unvisited keys being reclaimed on each engine. The demo checks the retained buffer counts and the persistent control keys. Add `--measure` for a small repeated loopback experiment.

The expiration reference model completed 5,000 seeded histories with 297,562 operations. The metadata stress suite also ran 100,000 deadline replacements and 10,000 churn rounds. [Reproduction commands and results](docs/expiration.md#phase-7e-verification)

### Append-only persistence

```powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --appendfsync always --interactive
```

Persistence is disabled by default. If enabled, the default file is `ferrumdb.aof` in the working directory. `always` synchronizes each complete mutation record before acknowledging it. `everysec` acknowledges complete writes and synchronizes dirty records on an approximately one-second schedule. `no` relies on OS writeback between commands. All enabled policies synchronize the journal on successful graceful shutdown.

Restart with the same path to recover values and absolute deadlines. The default `--aof-recovery strict` refuses damaged or incomplete journals. Choose `--aof-recovery truncate-tail` to back up the original before repairing an incomplete final frame.

Run `cargo build --release` followed by `python -B examples/crash_recovery.py` for an isolated crash, restart and repair demonstration on both engines. Add `--measure` for matched release SET trials across all durability configurations. [File format, guarantees and measurements](docs/persistence.md)

### Snapshots and journal compaction

| Command | Result |
| --- | --- |
| `SAVE` | Writes a consistent snapshot to the configured `--snapshot-file` and returns `+OK` |
| `FERRUMDB.COMPACT` | Replaces the active AOF with a compact image of the live data and returns `+OK` |

```powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --snapshot-file target/demo.snap --interactive
```

Run SAVE and FERRUMDB.COMPACT from a local RESP2 client. Both block execution on the database until publication finishes. Use `--restore-snapshot target/demo.snap` to load a snapshot explicitly. When also enabling AOF, supply a new journal path. Ordinary AOF startup recovers only the configured journal. Leave the sibling `.ferrumdb-lock` files in place. [Snapshot format, recovery and file replacement](docs/persistence.md#database-snapshots-and-aof-compaction)

Run `cargo build --release`, then `python -B examples/compaction.py` to see a verified snapshot, compaction and restart on each engine. Add `--measure` for repeated trials at 1,000 and 5,000 base keys. [Observed results](docs/persistence.md#phase-8c-demonstration-and-measurements)

### Dataset memory budgets

```powershell
cargo run --release -- --maxmemory 64MiB --maxmemory-policy noeviction
```

The limit counts stored key and value lengths. Zero disables enforcement. Under the default `noeviction` policy a write that would grow the dataset beyond the limit receives a Redis-style OOM reply. Reads, deletions, equal-size replacements and shrinking writes remain available. AOF or snapshot recovery keeps live data intact even if it exceeds the new limit. [Budget definition, expiration and persistence](docs/memory-management.md)

Run `cargo build --release` followed by `python -B examples/memory_budget.py` for a live demo on both engines. Add `--measure` for repeated release GET and SET trials.

### Eviction

```powershell
cargo run --release -- --maxmemory 64MiB --maxmemory-policy allkeys-lru
```

| Policy | Makes room by removing |
| --- | --- |
| `noeviction` | Nothing. The write gets an OOM error |
| `allkeys-lru` | The least recently used key |
| `allkeys-lfu` | The least frequently used key, with aging counters |
| `volatile-ttl` | The key with the nearest deadline |

Victims are exact and are found without scanning the keyspace. A write that cannot fit evicts nothing. Evictions share the write's AOF frame, so recovery cannot bring an evicted key back beside the new value. INFO STATS reports `evicted_keys` separately from expirations and deletions.

Run `cargo build --release` followed by `python -B examples/cache_workload.py` to compare hit rate, evictions and memory use for each policy on the same trace. [Design, Redis differences and results](docs/eviction.md)

### INFO and server statistics

Send `INFO [section ...]` as a RESP2 command. Section names are ASCII case-insensitive. The server returns one bulk string containing CRLF-terminated fields in the order below. A blank line separates sections.

| Section | Contents |
| --- | --- |
| `SERVER` | FerrumDB package version, monotonic uptime, TCP port, pointer width and OS |
| `CLIENTS` | Active, maximum and peak clients, admissions, rejections, closures and timeouts |
| `MEMORY` | Logical key and value lengths, retained vector capacities, peak dataset bytes and the per-string limit |
| `STATS` | Accepted connections, processed commands, outcomes, protocol errors, storage mutations, evictions, immediate, lazy and active expiration totals, maintenance cycles, clock errors, stored volatile and persistent counts, and deadline-index entries and key-buffer capacity |
| `KEYSPACE` | A `db0` row only when the database contains keys. `keys` and `expires` count physical records and stored deadlines. Unvisited expired records remain included. |
| `PERSISTENCE` | Journal policy, byte size, frame counts, sync and recovery timing, snapshot and compaction outcomes |

`INFO`, `INFO DEFAULT`, `INFO ALL` and `INFO EVERYTHING` select all six supported sections. Duplicate names yield one section. Unknown names are ignored. If none match, the result is an empty bulk string (`$0\r\n\r\n`). Section selection follows the [Redis INFO conventions](https://redis.io/docs/latest/commands/info/) for this subset.

For example, `INFO KEYSPACE SERVER` returned sections in server order on a local Windows run. Uptime, port, platform and key count depend on the running instance.

~~~text
# Server
ferrumdb_version:0.1.0
uptime_in_seconds:0
uptime_in_days:0
tcp_port:6380
arch_bits:64
os:windows

# Keyspace
db0:keys=4,expires=0,avg_ttl=0
~~~

`INFO STATS` includes the current accepted connection and all earlier completed requests. The current INFO request counts after its snapshot. A complete but invalid command increments the command error count. Malformed or truncated RESP2 increments the protocol error count and closes that connection. Storage failures and rejected conditions have separate counters.

INFO reads a constant-time storage snapshot. Work scales with the section arguments and the bounded report size. No key scan is needed. Memory figures describe logical data and retained byte buffers. They exclude the hash table, allocator overhead and process RSS. See [metric definitions and lifecycle](docs/architecture.md#phase-5e-server-observability).

### Strings and database size

`APPEND key value` concatenates raw bytes. A missing key takes the supplied value, even when it is empty. Appending an empty suffix to an existing string preserves its bytes. Every successful append counts as one write. `STRLEN key` returns the byte length. An empty string and a missing key both return zero, and only the empty string contributes to `DBSIZE`. STRLEN may reclaim a due key. DBSIZE reads only the physical count.

Try these operations on a fresh database. Quotation marks below delimit the example payloads.

| Command | Logical reply |
| --- | --- |
| `SET name Sarthak` | `OK` |
| `APPEND name " Jagota"` | `14` |
| `GET name` | `"Sarthak Jagota"` |
| `APPEND text "é"` | `2` |
| `APPEND text "🦀"` | `6` |
| `STRLEN text` | `6` |
| `APPEND empty ""` | `0` |
| `DBSIZE` | `3` |

DBSIZE counts physically stored keys in O(1) time. STRLEN reads the vector length after a key lookup. APPEND can reuse spare capacity or allocate a larger buffer and copy the existing payload. Both engines serialize size validation and the write together. See [ownership and costs](docs/architecture.md#phase-5d-strings-and-database-size).

### String size policy

FerrumDB accepts a stored value of **at most 16 MiB (16,777,216 bytes)** through SET, SET NX, SET XX, MSET and APPEND. This is a FerrumDB policy. It applies to direct command calls and TCP requests. The standalone Store API remains independent.

| Boundary | What it measures | Limit |
| --- | --- | --- |
| Incoming bulk string | One decoded payload | 16 MiB |
| Incoming RESP2 frame | One complete request including framing | 32 MiB |
| Stored string | Final logical value length including all appends | 16 MiB |
| Encoded MGET reply | Entire array including framing, repeated values and misses | 32 MiB |
| Logical dataset | Stored key and value lengths | Optional `--maxmemory` budget |

At the limit, an empty append succeeds. One more byte returns `-ERR string exceeds configured limit\r\n`. The old bytes, retained capacities and counters survive unchanged, and the connection stays open. An oversized incoming bulk declaration fails earlier with a protocol error and closes that connection. The dispatcher validates every MSET value before any write.

Retained vector capacities include spare space and can exceed logical lengths. The dataset budget excludes that spare allocation, map storage and temporary buffers. [Storage statistics](#storage-statistics)

### Integer counters

A missing key starts at zero. On a fresh key, `DECR visits` returns `:-1\r\n`. Next, `INCRBY visits 5` returns `:4\r\n`. Each success stores canonical decimal bytes, so `GET` and `MGET` return bulk strings. A negative decrement increases the counter. A zero operand still writes the result and creates a missing key.

Send each operand as a bulk string. Both operands and stored values must match `0` or `-?[1-9][0-9]*` in ASCII and fall within `-9223372036854775808` through `9223372036854775807`. Empty strings, `+1`, `01`, `-0`, whitespace, fractions, exponents and binary junk fail validation. The rules apply when doing arithmetic. SET can still store any bytes.

| Example | Exact reply |
| --- | --- |
| `INCRBY visits 01` or `INCR` on nonnumeric data | `-ERR value is not an integer or out of range\r\n` |
| `INCR` on `9223372036854775807` | `-ERR increment or decrement would overflow\r\n` |
| `DECRBY visits -9223372036854775808` | `-ERR decrement would overflow\r\n` |
| `INCR` without a key | `-ERR wrong number of arguments for 'incr' command\r\n` |

[Redis rejects the minimum decrement](https://github.com/redis/redis/blob/unstable/src/t_string.c) before accessing the key because negating it would overflow. FerrumDB applies this rule even to a stored `-1`. `INCRBY` accepts that same minimum operand when the result fits. The direct storage API uses checked subtraction and can subtract the minimum from itself.

Both engines keep the entire read, check and write atomic. A successful update counts one write and updates retained bytes, capacities and the logical peak. Errors leave data unchanged and the connection usable. Invalid operands, types and arities leave storage statistics unchanged and count as command errors. An invalid stored integer or an out-of-range result counts one failed mutation. See the [integer command design](docs/architecture.md#phase-5c-integer-commands).

### Pipeline example

Send these as consecutive RESP2 arrays on a fresh database. Replies appear in order.

| Command | Logical reply |
| --- | --- |
| `MSET a 1 b 2` | `OK` |
| `MGET a b missing` | `["1", "2", nil]` |
| `SET a 10 NX` | `nil` |
| `SET b 20 XX` | `OK` |
| `MGET a b a` | `["1", "20", "1"]` |
| `DEL a` | `1` |
| `EXISTS a b` | `1` |

Each connection has its own decoder and buffers. The dispatcher borrows one server-level store. SET and MSET move key and value buffers into the storage API. GET and MGET copy stored bytes into owned responses before encoding. Reads, PING, ECHO and syntax errors leave storage accounting unchanged. The server counts each completed command separately. See the [batch and response design](docs/architecture.md#phase-5b-multi-key-commands-and-conditional-writes).

A valid frame with a command error gets one bounded `-ERR` reply. The connection stays open. A malformed, oversized or truncated input frame ends that connection after a best-effort error. An incomplete command never executes. A completed mutation can survive a failed reply write. See [ownership and failure boundaries](docs/architecture.md#phase-5a-core-database-commands).

## Objectives

- Implement RESP2 directly and validate the supported Redis commands with `redis-cli`.
- Keep transport, protocol, command execution, and storage independently testable.
- Define expiration, eviction, and durability behavior before relying on each feature.
- Measure throughput and latency against Redis using reproducible workloads and comparable settings.

## Roadmap

- [x] Cargo project, version banner, and startup smoke test
- [x] Sequential TCP listener and loopback integration tests
- [x] RESP2 frame types and binary-safe encoding
- [x] Stateless RESP2 decoding with size, depth, and node limits
- [x] Incremental RESP2 decoding across fragmented reads
- [x] Bounded property and differential testing of the protocol library
- [x] RESP2 over TCP with PING, ECHO, persistent connections and pipelining
- [x] Concurrent TCP connections with one standard-library thread per client and atomic commands
- [ ] Explore asynchronous socket I/O with Tokio
- [x] Independent RESP2 checks with redis-py and server statistics through INFO
- [x] Byte-for-byte comparison with real Redis servers, and a redis-cli check
- [x] Standalone in-memory storage with binary keys and string values
- [x] Conditional writes, ordered batches, checked counters, append and byte length
- [x] Per-store memory and mutation statistics with constant-time snapshots
- [x] Reproducible in-process storage benchmarks and a measured baseline
- [x] Loopback RESP2 workload, latency, pipeline and mutex measurements
- [x] Experimental single-owner execution and [matched engine comparison](benchmarks/results/engine_comparison/report.md)
- [x] Network SET, GET, DEL and EXISTS with one in-memory database per server
- [x] Network MSET, bounded MGET and SET with NX or XX
- [x] Network INCR, DECR, INCRBY and DECRBY with checked signed arithmetic
- [x] Network APPEND, STRLEN and DBSIZE with a per-string size limit
- [ ] Add further Redis data structures
- [x] Internal millisecond deadlines and lazy key expiration
- [x] Public expiration commands and SET expiration options
- [x] Bounded active cleanup and configurable maintenance
- [x] Configurable logical dataset budgets with the noeviction policy
- [x] LRU, LFU and nearest-deadline eviction policies
- [x] Optional append-only persistence and strict startup recovery
- [x] Every-second journal sync, explicit tail repair with backup and crash recovery verification
- [x] Snapshot creation, explicit restoration and synchronous AOF compaction
- [x] Measured final optimization with [matched before-and-after results](docs/performance.md)
- [ ] Primary-replica replication
- [x] [Matched performance comparison with Redis](docs/reliability.md#comparison-with-redis)
- [x] [Final reliability checks and audit](docs/reliability.md)
- [x] [Continuous integration](.github/workflows/ci.yml) and a [Docker image](docs/deployment.md) built from source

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

Lookups hash the key bytes, so longer keys cost more to process. The [storage design](docs/architecture.md#phase-4a-in-memory-storage) explains collisions, resizing, memory use and the independent reference model. Keyed reads require `&mut Store` for lazy removal. The standalone store has no configured memory limit or eviction. The server owns the optional AOF.

### Extended storage operations

These methods are available through `ferrumdb::storage::Store`. The [command table](#supported-commands) lists the subset available over TCP. The Redis links describe the command semantics that guide the library.

| Methods | Behavior |
| --- | --- |
| `set_if_absent`, `set_if_present` | [SET NX and XX](https://redis.io/docs/latest/commands/set/) return whether the write was applied. Failed conditions preserve the key's state. |
| `mget`, `mset` | [MGET](https://redis.io/docs/latest/commands/mget/) returns borrowed values in request order with duplicates and `None` for misses. [MSET](https://redis.io/docs/latest/commands/mset/) consumes complete pairs in order. The final pair for a key wins. |
| `exists`, `delete_many` | [EXISTS](https://redis.io/docs/latest/commands/exists/) counts every occurrence of a present key. [DEL](https://redis.io/docs/latest/commands/del/) counts each removed key once. |
| `incr`, `decr`, `incr_by`, `decr_by` | [Signed counters](https://redis.io/docs/latest/commands/incr/) start at zero if missing. Checked arithmetic returns the result and stores its decimal bytes. |
| `append`, `strlen` | [APPEND](https://redis.io/docs/latest/commands/append/) adds arbitrary bytes and returns the new length. [STRLEN](https://redis.io/docs/latest/commands/strlen/) counts bytes, with zero for missing and empty strings. |

Integers must be `0` or decimal ASCII digits starting with 1–9, optionally preceded by a minus sign, within `i64` range. The store rejects `+1`, `01`, `-0`, whitespace and binary junk. `InvalidInteger`, `IntegerOverflow` and `LengthOverflow` leave logical contents unchanged. See [ownership, costs and operation guarantees](docs/architecture.md#phase-4b-extended-storage).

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

### Storage statistics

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

Logical bytes and retained capacities describe different parts of memory usage. Capacity fields exclude map buckets, allocator metadata, fragmentation, stack space and values returned to the caller. `INFO MEMORY` reports the logical budget and retained capacities separately. [Accounting and verification](docs/architecture.md#phase-4c-memory-accounting)

## Network performance

Phase 10A grouped pipelined replies and sped up journal checksums. With eight clients and 16 commands per batch, median GET throughput rose from **207,905 to 628,007 commands/s** and SET from **187,137 to 445,625**. Commands sent one at a time did not change measurably. See the [measurements, charts and rejected ideas](docs/performance.md).

The [fixed-duration experiments](benchmarks/results/tail_latency/report.md) measure p99.9 and p99.99, compare worker progress and match individual GET delays to server lock timings. Run `python -B benchmarks/tail_runner.py --output target/tail-smoke` for an isolated smoke test.

On one Windows 11 host with a Core i5-12450H, the default release server handled a median **37,262 GET/s with one client** and **157,979 GET/s with 16 clients** over loopback. GET p99 rose from 54.6 to 204.9 µs. These are three-run medians at depth one, with 10,000 keys and 64-byte values. See the [network measurements and limits](docs/network-benchmarks.md) and [charts](benchmarks/results/network/report.md).

## Storage performance

These are **single-threaded, in-process storage benchmarks** on a Core i5-12450H with 16 GiB RAM, Windows 11 and Rust 1.100.1. With one million 16-byte keys and 64-byte values, a borrowed GET hit averaged **332.52 ns** in shuffled order (95% confidence interval 308.88–354.31 ns) and **26.53 ns** for one repeated key. These measurements exclude networking and payload copying.

See [methodology, workloads and results](docs/benchmarks.md) for the quick profile, full tables and limitations. To check fixtures, run the full profile and export a local CSV, use the following commands in order.

```sh
cargo bench --bench storage -- --test
cargo bench --bench storage -- --save-baseline phase4d --plotting-backend plotters
python benchmarks/export.py
python benchmarks/report.py target/storage_baseline.csv
```

To explore the [recorded baseline](benchmarks/results/storage_baseline.csv) without rerunning the benchmarks, run `python benchmarks/report.py` and open `target/storage-report.html`.

## Encode a RESP2 frame

Use `ferrumdb::protocol` to append a frame to a reusable byte buffer. This example encodes a two-element array.

```rust
use ferrumdb::protocol::{Frame, encode};

fn main() -> std::io::Result<()> {
    let frame = Frame::Array(vec![
        Frame::BulkString(b"ECHO".to_vec()),
        Frame::BulkString(b"hello".to_vec()),
    ]);
    let mut output = Vec::new();
    encode(&frame, &mut output)?;
    assert_eq!(output, b"*2\r\n$4\r\nECHO\r\n$5\r\nhello\r\n");
    Ok(())
}
```

The table shows wire bytes with escaped carriage returns and line feeds. The format follows the [Redis protocol specification](https://redis.io/docs/latest/develop/reference/protocol-spec/).

| Frame | Example wire bytes |
| --- | --- |
| `SimpleString(String)` | `+OK\r\n` |
| `Error(String)` | `-ERR unknown command\r\n` |
| `Integer(i64)` | `:-42\r\n` |
| `BulkString(Vec<u8>)` | `$5\r\nhello\r\n` or empty `$0\r\n\r\n` |
| `NullBulkString` | `$-1\r\n` |
| `Array(Vec<Frame>)` | `*1\r\n:7\r\n` or empty `*0\r\n` |
| `NullArray` | `*-1\r\n` |

Bulk lengths count bytes, including embedded CRLF, zero bytes, and invalid UTF-8. Array lengths count immediate elements. Empty values have length zero. Null values use a length of `-1` and carry no payload.

The encoder rejects CR or LF in simple strings and error messages, and limits nesting to 64 arrays per path. Invalid input leaves the destination intact. See the [encoding design](docs/architecture.md#phase-3a-resp2-encoding) for error handling and depth rules.

## Decode a RESP2 frame

`decode(input: &[u8]) -> Result<Option<(Frame, usize)>, ProtocolError>` reads one value from an immutable slice. Use the byte count to advance through a pipeline.

```rust
use ferrumdb::protocol::{Frame, ProtocolError, decode};

fn main() -> Result<(), ProtocolError> {
    let input = b"+OK\r\n:42\r\n$5\r\nhel";
    let mut remaining = &input[..];
    while let Some((frame, consumed)) = decode(remaining)? {
        println!("{frame:?}");
        remaining = &remaining[consumed..];
    }
    assert_eq!(remaining, b"$5\r\nhel");
    assert_eq!(decode(b"$5\r\nhello\r\n")?, Some((Frame::BulkString(b"hello".to_vec()), 11)));
    Ok(())
}
```

| Result | Caller action |
| --- | --- |
| `Ok(Some((frame, consumed)))` | Use the owned value and advance exactly `consumed` bytes. |
| `Ok(None)` | Keep the entire undecoded suffix, append more bytes, and retry. |
| `Err(error)` | Handle malformed input or a limit violation. Retrying the same prefix cannot repair it. |

Simple strings and errors require valid UTF-8 because they use Rust `String`. Bulk strings preserve arbitrary bytes. FerrumDB limits each decoded frame to 32 MiB, each bulk payload to 16 MiB, each line to 64 KiB of content, each array to 65,536 elements, and the entire tree to 100,000 nodes and 64 array levels. The first frame's budget excludes trailing pipeline bytes.

Each stateless call borrows input and allocates owned values as they complete. Resubmitting a growing prefix repeats earlier work and can become quadratic across calls.

## Decode fragmented input

Create one `IncrementalDecoder` per stream. Feed it only new bytes. Each successful call returns the number of bytes consumed from that slice and at most one frame. The caller owns any remaining suffix.

```rust
use ferrumdb::protocol::{Frame, IncrementalDecoder, ProtocolError};

fn main() -> Result<(), ProtocolError> {
    let mut decoder = IncrementalDecoder::new();
    assert_eq!(decoder.feed(b"$5\r\nhel")?, (7, None));

    let tail = b"lo\r\n+OK\r\n";
    let (used, frame) = decoder.feed(tail)?;
    assert_eq!(used, 4);
    assert_eq!(frame, Some(Frame::BulkString(b"hello".to_vec())));
    assert_eq!(decoder.feed(&tail[used..])?, (5, Some(Frame::SimpleString("OK".into()))));
    assert!(decoder.is_idle());
    decoder.finish()
}
```

An empty slice returns `(0, None)` on a healthy decoder. Call `finish()` at EOF. It succeeds at a frame boundary and reports `TruncatedFrame` for incomplete input. After any error, further calls return `DecoderFailed` until `reset()` drops partial data and starts a fresh stream. A caller must establish a valid restart boundary or close the connection.

Both decoders enforce the same six limits. The incremental decoder holds a partial value and a stack of unfinished arrays, moving completed children into their parents. Over N new bytes, parsing takes amortized O(N) work, even with one-byte fragments. Memory includes owned payloads, child vectors and the bounded stack. See the [state machine and allocation details](docs/architecture.md#phase-3c-incremental-resp2-decoding).

### Fragmented-array experiment

Run `cargo run --release --example fragmented_array` to compare the two library APIs. On a local Windows 11 laptop with an i5-12450H, the median for 2,000 integers in 16-byte chunks was 16,462.72 µs for growing stateless prefixes and 50.66 µs for incremental feeds. The [full results and methodology](docs/architecture.md#fragmented-array-experiment) cover four input sizes. The experiment measures in-memory parsing only.

## Build and run

You need Rust 1.89 or newer. CI and the measurements use Rust 1.100.1. Run these commands from the repository root.

```sh
git clone https://github.com/SarthakJagota/ferrum-db.git
cd ferrum-db
cargo build --release --locked
cargo run --release --locked
```

To install the `ferrumdb` command for your user, run `cargo install --locked --path .`.

After a successful bind, the server displays these lines and waits for connections.

```text
FerrumDB v0.1.0
Listening on 127.0.0.1:6380
```

Select an engine on startup. The dedicated queue accepts 1–65,536 messages and defaults to 1,024. Run one server at a time on a given port.

```sh
cargo run --release -- --engine mutex
cargo run --release -- --engine dedicated --queue-capacity 1024
```

### Configuration examples

```sh
# In memory: data is lost when the server stops
ferrumdb

# Persistent: replay the journal on start, sync it every second
ferrumdb --appendonly yes --aof-file ferrumdb.aof --appendfsync everysec

# Cache: hold at most 64 MiB of keys and values, evict the least recently used
ferrumdb --maxmemory 64MiB --maxmemory-policy allkeys-lru
```

Without installing, replace `ferrumdb` with `cargo run --release --`.

### Docker

```sh
docker build --tag ferrumdb:dev .
docker run --rm --name ferrumdb --publish 127.0.0.1:6380:6380 ferrumdb:dev
```

**Keep `127.0.0.1:` in `--publish`.** FerrumDB has no authentication or TLS and must never be reachable from an untrusted network. The [deployment guide](docs/deployment.md) covers persistent volumes, the health check, Compose examples and shutdown.

### Options and shutdown

Use `cargo run -- --port 0` to let the OS choose a free port, or `--port PORT` to select one. The banner prints the actual address. The standard-library examples below use the default port. Ctrl+C or SIGTERM stops the server gracefully. With `--interactive` you can also type `shutdown` or `quit`. If the port is occupied, startup fails with the address and the operating system's error. To print the version and exit without binding a socket, run `cargo run -- --version`.

Use `cargo run -- --help` for all options. Timeouts use whole seconds. A response has 30 seconds to write by default. Shutdown allows 5 seconds before forcing remaining sockets closed. Restart recovery requires enabling the AOF.

```sh
cargo run --release -- --interactive --max-clients 64 --idle-timeout 30
```

After `cargo build --release`, run `python -B examples/connection_management.py` to see admission, idle expiry and local shutdown on both engines. Add `--stress` for eight bounded connection waves.

## Try the server

Keep `cargo run` open. In a second terminal, run the Python 3 demonstrations. All three use only the standard library. On Windows, `py -3` can replace `python`.

```sh
python examples/resp2_client.py
python examples/database_client.py
python -B examples/concurrent_clients.py --clients 10 --operations 100
```

The [concurrent demo](examples/concurrent_clients.py) keeps one coordinator and ten workers connected by default. Each worker checks a shared value, competes for a key with SET NX, writes a private key and increments a common counter 100 times. The coordinator verifies every reply from 1 through 1,000 exactly once, reads INFO STATS and removes only the demo's uniquely prefixed keys. Statistics include all activity since server startup. Use `--port` for another loopback port. This checks correctness. For storage measurements see [benchmarks](docs/benchmarks.md).

The [smoke client](examples/resp2_client.py) checks four exact replies on one socket, including a pipeline of `PING hello` and a binary `ECHO`. It loops over short reads, closes the write side and checks for EOF. A mismatch, timeout or premature disconnect produces a nonzero exit code.

The [database client](examples/database_client.py) prints INFO before insertion, MEMORY and KEYSPACE after writes, STATS and filtered sections after a pipeline, and MEMORY after cleanup. It records the starting DBSIZE, then checks repeated binary and UTF-8 appends, byte lengths, empty strings and arithmetic on appended digits. It verifies appended data, MSET results and a negative counter after reconnecting. It pipelines all four integer commands and checks GET and MGET, signed operands, overflow, invalid numbers and recovery. It also verifies bounded arrays, binary and empty values, duplicate positions, conditional writes, invalid batches and unsupported options. It checks a unique key prefix before writing, removes its own keys and verifies that DBSIZE returns to the baseline. Other clients changing the key count between connections can affect this check. Each client exits with a nonzero status on a mismatch.

If `redis-cli` is installed and supports `-2`, try these RESP2 commands against a fresh local FerrumDB process. Each invocation opens its own connection.

```sh
redis-cli -2 -h 127.0.0.1 -p 6380 PING
redis-cli -2 -h 127.0.0.1 -p 6380 PING hello
redis-cli -2 -h 127.0.0.1 -p 6380 ECHO FerrumDB
redis-cli -2 -h 127.0.0.1 -p 6380 SET demo:name Sarthak
redis-cli -2 -h 127.0.0.1 -p 6380 GET demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 EXISTS demo:name demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 DEL demo:name demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 GET demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 MSET demo:a 1 demo:b 2
redis-cli -2 -h 127.0.0.1 -p 6380 MGET demo:a demo:b demo:missing
redis-cli -2 -h 127.0.0.1 -p 6380 SET demo:a 10 NX
redis-cli -2 -h 127.0.0.1 -p 6380 SET demo:a 10 XX
redis-cli -2 -h 127.0.0.1 -p 6380 DEL demo:a demo:b
```

Expect `PONG`, `hello`, `FerrumDB`, `OK`, `Sarthak`, `2`, `1` and a null reply for the first eight calls. The remaining five return `OK`, `["1", "2", nil]`, a null reply, `OK` and `2`. These examples are for manual checks.

### Independent client verification

The optional [redis-py check](tests/redis_interop.py) runs both engines in turn on private loopback ports, exercises all 23 server commands and stops each process. It requires no separately running Redis instance. Run from the repository root in PowerShell.

~~~powershell
cargo build --release
python -m venv target/interop-env
.\target\interop-env\Scripts\python.exe -m pip --require-virtualenv install --require-hashes -r tests/requirements-interop.txt
.\target\interop-env\Scripts\python.exe -B tests/redis_interop.py
.\target\interop-env\Scripts\python.exe -B tests/redis_concurrency.py
~~~

On Linux or macOS use `target/interop-env/bin/python` for the last three commands. The optional package stays under Git-ignored `target/`. The server and standard-library demos have no Python package dependency.

The verified configuration uses `protocol=2`, `db=0`, `driver_info=None`, one connection per pool and `pipeline(transaction=False)`. The [concurrent check](tests/redis_concurrency.py) starts a separate private server and uses ten independent pools plus a coordinator. It verifies cross-client reads, atomic increments, conditional writes, pipeline error isolation and cleanup. Default driver metadata caused two optional CLIENT SETINFO errors on connection. The client ignored them and continued. See the [compatibility matrix](docs/compatibility.md) for tested syntax and known gaps.

### Comparison with Redis and reliability checks

The [differential test](tests/redis_differential.py) compares every reply with a real `redis-server` that you supply. The [reliability checks](tests/reliability.py) need only Python and a release build. Both start private servers and stop them. See the [compatibility and reliability report](docs/reliability.md) for results, defects found and limits.

```sh
cargo build --release
python -B tests/reliability.py
python3 -B tests/redis_differential.py --redis-server /path/to/redis-server
```

## Development checks

Install `rustfmt` and Clippy with `rustup component add rustfmt clippy` if your toolchain is missing them.

These are the steps that [CI](.github/workflows/ci.yml) runs on Linux and Windows. `Cargo.lock` fixes every dependency version. To match CI's compiler, run `rustup toolchain install 1.100.1` and put `+1.100.1` after `cargo`. Run the test suites one at a time, because some tests have time limits.

```sh
cargo fmt --check
cargo check --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --release
cargo test --locked --all-features
cargo build --locked --release
python -B -m unittest discover -s tests -p "test_*.py"
python -B tests/reliability.py --seconds 5
cargo bench --locked --bench storage -- --test
docker build --tag ferrumdb:dev .
python -B tests/docker_smoke.py --image ferrumdb:dev
```

The benchmark command runs each benchmark once to prove that it works. CI records no timings, because shared machines are too noisy.

Run `cargo test --test concurrency` for coordinated TCP races. Add `-- --test-threads=1` to run the tests one at a time while each test still uses concurrent clients.

Run `cargo test --lib command::tests` to check dispatch without sockets or `cargo test --test tcp_server` for TCP exchanges. Run `cargo test --lib --test resp2_decoder --test resp2_incremental` for decoder checks or `cargo test --test resp2_encoder` for the encoder. Networking tests bind to `127.0.0.1:0` so the OS assigns a free port to each test. You can run them while the server is listening on port 6380.

### Command properties

`cargo test --test command_properties` checks fragmented pipelines against sequential execution and an independent four-slot model. The eight integration properties include append-created keys, byte lengths, distinct counts, signed arithmetic against an independent `i128` model, operand rejection, ordered batches, NX and XX membership, and invalid MSET and DEL requests. Two command unit properties check MGET wire sizes and append histories with small limits. Run `python -B tests/test_database_client.py` for the demonstration parser checks. Each property defaults to 256 cases with seed `314159`. To run 2,000 cases per property in PowerShell, use a separate terminal or clear the settings afterward.

```powershell
$env:PROPTEST_RNG_SEED = '271828'
$env:PROPTEST_CASES = '2000'
cargo test --release --test command_properties
cargo test --release --lib command::tests::batches::predicted_bulk_array_size_matches_encoding -- --exact
cargo test --release --lib command::tests::strings_and_size::bounded_appends_match_concatenation_or_preserve_all_state -- --exact
Remove-Item Env:PROPTEST_RNG_SEED, Env:PROPTEST_CASES
```

In Git Bash prefix each Cargo invocation with `PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000`. Keep useful failure seeds in `tests/command_properties.proptest-regressions`.

### Storage tests

Run `cargo test --test storage_stats` for public statistics checks and `cargo test --lib storage::stats::tests` for full-map comparisons, stress tests and two generated properties. The accounting properties use the same case counts and seeds as the other suites. Failure seeds are saved in `src/storage/stats/tests.proptest-regressions`.

`cargo test --test storage --test storage_operations --test storage_properties` runs deterministic API tests and 12 properties. Run `cargo test --doc` for both storage examples. Each property uses 256 cases with seed `314159` by default. To isolate the linear reference model, run `cargo test --test storage_properties operations_match_linear_model -- --exact`.

For 2,000 cases per property, use a second seed. Keep useful failure seeds in `tests/storage_properties.proptest-regressions`.

**Git Bash**

```bash
PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000 cargo test --release --lib storage::stats::tests
PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000 cargo test --release --test storage_properties
```

**PowerShell**

```powershell
$env:PROPTEST_RNG_SEED = '271828'
$env:PROPTEST_CASES = '2000'
cargo test --release --lib storage::stats::tests
cargo test --release --test storage_properties
Remove-Item Env:PROPTEST_RNG_SEED, Env:PROPTEST_CASES
```

### Generated protocol tests

`cargo test --test resp2_properties` runs seven in-memory properties with 256 cases each. The default seed is `314159`. The test-only `proptest` dependency generates bounded frame trees, binary payloads, uneven fragments and pipelines. Existing unit and integration tests cover exact wire examples, malformed input, state transitions and full protocol limits. See the [testing strategy](docs/architecture.md#phase-3d-protocol-testing) for the generator bounds and checks.

The first command in each example selects one property. The extended run uses 2,000 cases per property and a second seed. To replay a failure, use the same seed, case count, property name and locked versions.

**Git Bash**

```bash
cargo test --test resp2_properties fragmentation_independence -- --exact
PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000 cargo test --release --test resp2_properties
```

**PowerShell**

```powershell
cargo test --test resp2_properties fragmentation_independence -- --exact
$env:PROPTEST_RNG_SEED = '271828'
$env:PROPTEST_CASES = '2000'
cargo test --release --test resp2_properties
Remove-Item Env:PROPTEST_RNG_SEED, Env:PROPTEST_CASES
```

On failure, proptest tries smaller inputs and prints the minimized example. Keep useful seeds in `tests/resp2_properties.proptest-regressions`. Cargo reruns them with the property suite. Add a small deterministic regression test for a confirmed bug so the example survives generator changes.

## Current limitations

FerrumDB is an educational project. It implements a [subset of Redis commands](docs/compatibility.md) and is unsuitable for production use. The executable listens on 127.0.0.1 unless you pass `--bind`. **It has no authentication, access control or TLS**, so never expose it to an untrusted network. [Security and exposure](docs/reliability.md#security-and-exposure) Each connected client consumes a thread, a socket and private buffers. The default admission limit is 128 clients. Idle expiry is disabled by default. Active sockets and large buffers can still exhaust resources, and large commands delay other commands on either engine. A poisoned mutex or failed database owner requires a restart. Inline commands, RESP3, MSETNX, INCRBYFLOAT and the SET GET modifier are unsupported over TCP.

The noeviction policy can reclaim due records during admission. Its logical budget leaves runtime buffers, allocator overhead and OS memory outside the limit. Strict AOF recovery is the default. Journals grow until compacted, and an `everysec` sync can take longer than its scheduled interval. [Memory limitations](docs/memory-management.md) · [Persistence limits](docs/persistence.md#synchronization-and-acknowledgement)
