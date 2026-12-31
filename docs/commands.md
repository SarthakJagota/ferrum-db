# Commands

All 23 commands with their options, exact replies and limits. For differences from Redis, see the [compatibility matrix](compatibility.md).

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

## Key expiration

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

## Active expiration

The server checks the earliest indexed deadlines every 100 ms by default and removes at most 128 keys per cycle. Use `--expiry-interval-ms MS` to change the interval. Set it to zero for lazy expiration alone. `--expiry-batch-size COUNT` accepts 1 through 65,536. DBSIZE and INFO KEYSPACE count physical records, so due keys can remain visible in those counts until cleanup.

Run `cargo build --release` and `python -B examples/active_expiration.py` to observe 1,000 unvisited keys being reclaimed on each engine. The demo checks the retained buffer counts and the persistent control keys. Add `--measure` for a small repeated loopback experiment.

The expiration reference model completed 5,000 seeded histories with 297,562 operations. The metadata stress suite also ran 100,000 deadline replacements and 10,000 churn rounds. [Reproduction commands and results](expiration.md#phase-7e-verification)

## Append-only persistence

```powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --appendfsync always --interactive
```

Persistence is disabled by default. If enabled, the default file is `ferrumdb.aof` in the working directory. `always` synchronizes each complete mutation record before acknowledging it. `everysec` acknowledges complete writes and synchronizes dirty records on an approximately one-second schedule. `no` relies on OS writeback between commands. All enabled policies synchronize the journal on successful graceful shutdown.

Restart with the same path to recover values and absolute deadlines. The default `--aof-recovery strict` refuses damaged or incomplete journals. Choose `--aof-recovery truncate-tail` to back up the original before repairing an incomplete final frame.

Run `cargo build --release` followed by `python -B examples/crash_recovery.py` for an isolated crash, restart and repair demonstration on both engines. Add `--measure` for matched release SET trials across all durability configurations. [File format, guarantees and measurements](persistence.md)

## Snapshots and journal compaction

| Command | Result |
| --- | --- |
| `SAVE` | Writes a consistent snapshot to the configured `--snapshot-file` and returns `+OK` |
| `FERRUMDB.COMPACT` | Replaces the active AOF with a compact image of the live data and returns `+OK` |

```powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --snapshot-file target/demo.snap --interactive
```

Run SAVE and FERRUMDB.COMPACT from a local RESP2 client. Both block execution on the database until publication finishes. Use `--restore-snapshot target/demo.snap` to load a snapshot explicitly. When also enabling AOF, supply a new journal path. Ordinary AOF startup recovers only the configured journal. Leave the sibling `.ferrumdb-lock` files in place. [Snapshot format, recovery and file replacement](persistence.md#database-snapshots-and-aof-compaction)

Run `cargo build --release`, then `python -B examples/compaction.py` to see a verified snapshot, compaction and restart on each engine. Add `--measure` for repeated trials at 1,000 and 5,000 base keys. [Observed results](persistence.md#phase-8c-demonstration-and-measurements)

## Dataset memory budgets

```powershell
cargo run --release -- --maxmemory 64MiB --maxmemory-policy noeviction
```

The limit counts stored key and value lengths. Zero disables enforcement. Under the default `noeviction` policy a write that would grow the dataset beyond the limit receives a Redis-style OOM reply. Reads, deletions, equal-size replacements and shrinking writes remain available. AOF or snapshot recovery keeps live data intact even if it exceeds the new limit. [Budget definition, expiration and persistence](memory-management.md)

Run `cargo build --release` followed by `python -B examples/memory_budget.py` for a live demo on both engines. Add `--measure` for repeated release GET and SET trials.

## Eviction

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

Run `cargo build --release` followed by `python -B examples/cache_workload.py` to compare hit rate, evictions and memory use for each policy on the same trace. [Design, Redis differences and results](eviction.md)

## INFO and server statistics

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

INFO reads a constant-time storage snapshot. Work scales with the section arguments and the bounded report size. No key scan is needed. Memory figures describe logical data and retained byte buffers. They exclude the hash table, allocator overhead and process RSS. See [metric definitions and lifecycle](architecture.md#phase-5e-server-observability).

## Strings and database size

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

DBSIZE counts physically stored keys in O(1) time. STRLEN reads the vector length after a key lookup. APPEND can reuse spare capacity or allocate a larger buffer and copy the existing payload. Both engines serialize size validation and the write together. See [ownership and costs](architecture.md#phase-5d-strings-and-database-size).

## String size policy

FerrumDB accepts a stored value of **at most 16 MiB (16,777,216 bytes)** through SET, SET NX, SET XX, MSET and APPEND. This is a FerrumDB policy. It applies to direct command calls and TCP requests. The standalone Store API remains independent.

| Boundary | What it measures | Limit |
| --- | --- | --- |
| Incoming bulk string | One decoded payload | 16 MiB |
| Incoming RESP2 frame | One complete request including framing | 32 MiB |
| Stored string | Final logical value length including all appends | 16 MiB |
| Encoded MGET reply | Entire array including framing, repeated values and misses | 32 MiB |
| Logical dataset | Stored key and value lengths | Optional `--maxmemory` budget |

At the limit, an empty append succeeds. One more byte returns `-ERR string exceeds configured limit\r\n`. The old bytes, retained capacities and counters survive unchanged, and the connection stays open. An oversized incoming bulk declaration fails earlier with a protocol error and closes that connection. The dispatcher validates every MSET value before any write.

Retained vector capacities include spare space and can exceed logical lengths. The dataset budget excludes that spare allocation, map storage and temporary buffers. [Storage statistics](storage.md#storage-statistics)

## Integer counters

A missing key starts at zero. On a fresh key, `DECR visits` returns `:-1\r\n`. Next, `INCRBY visits 5` returns `:4\r\n`. Each success stores canonical decimal bytes, so `GET` and `MGET` return bulk strings. A negative decrement increases the counter. A zero operand still writes the result and creates a missing key.

Send each operand as a bulk string. Both operands and stored values must match `0` or `-?[1-9][0-9]*` in ASCII and fall within `-9223372036854775808` through `9223372036854775807`. Empty strings, `+1`, `01`, `-0`, whitespace, fractions, exponents and binary junk fail validation. The rules apply when doing arithmetic. SET can still store any bytes.

| Example | Exact reply |
| --- | --- |
| `INCRBY visits 01` or `INCR` on nonnumeric data | `-ERR value is not an integer or out of range\r\n` |
| `INCR` on `9223372036854775807` | `-ERR increment or decrement would overflow\r\n` |
| `DECRBY visits -9223372036854775808` | `-ERR decrement would overflow\r\n` |
| `INCR` without a key | `-ERR wrong number of arguments for 'incr' command\r\n` |

[Redis rejects the minimum decrement](https://github.com/redis/redis/blob/unstable/src/t_string.c) before accessing the key because negating it would overflow. FerrumDB applies this rule even to a stored `-1`. `INCRBY` accepts that same minimum operand when the result fits. The direct storage API uses checked subtraction and can subtract the minimum from itself.

Both engines keep the entire read, check and write atomic. A successful update counts one write and updates retained bytes, capacities and the logical peak. Errors leave data unchanged and the connection usable. Invalid operands, types and arities leave storage statistics unchanged and count as command errors. An invalid stored integer or an out-of-range result counts one failed mutation. See the [integer command design](architecture.md#phase-5c-integer-commands).

## Pipeline example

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

Each connection has its own decoder and buffers. The dispatcher borrows one server-level store. SET and MSET move key and value buffers into the storage API. GET and MGET copy stored bytes into owned responses before encoding. Reads, PING, ECHO and syntax errors leave storage accounting unchanged. The server counts each completed command separately. See the [batch and response design](architecture.md#phase-5b-multi-key-commands-and-conditional-writes).

A valid frame with a command error gets one bounded `-ERR` reply. The connection stays open. A malformed, oversized or truncated input frame ends that connection after a best-effort error. An incomplete command never executes. A completed mutation can survive a failed reply write. See [ownership and failure boundaries](architecture.md#phase-5a-core-database-commands).
