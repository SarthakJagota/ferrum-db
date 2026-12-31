# FerrumDB Redis compatibility

FerrumDB 0.1.0 implements 23 commands over RESP2: 22 that Redis also has, and `FERRUMDB.COMPACT`. This is an educational project with no production readiness claim. It has no authentication and no TLS, and the executable listens on 127.0.0.1 by default. [Security and exposure](reliability.md#security-and-exposure)

## Comparison with real Redis servers

The [differential test](../tests/redis_differential.py) sends the same bytes to FerrumDB and to a private Redis server and compares the raw replies. It ran on Linux against Redis 8.12.2 and Redis 7.4.12, built from the official source archives after checking their published SHA-256 values. On each engine and against each version it compared:

- 348 fixed commands, covering every shared command except SAVE and INFO fields outside the keyspace section, with their options, limits, error texts and wrong argument counts
- 10 raw protocol inputs
- 48,001 commands in 400 seeded random histories on four shared keys
- a 16 MiB value, and eight commands under a memory limit that no write can meet

All replies were identical except for the 15 comparisons behind the differences below. The test holds the exact reply of both servers for each one, and fails if a new difference appears or a listed one disappears. Live TTL and PTTL replies may differ by up to 5 seconds, because the two servers read the clock at different moments.

| Difference | FerrumDB | Redis |
| --- | --- | --- |
| Repeated SET option, such as `XX XX` or `EX 100 EX 200` | `ERR syntax error` | Accepts it, and the last lifetime wins |
| `SET key value GET` | `ERR syntax error` | Returns the old value |
| Unknown EXPIRE option | `ERR unsupported expiration option` | `ERR Unsupported option` and the option's text |
| Unknown command | `ERR unknown command` | Adds the command name and its first arguments |
| `INFO keyspace` | `keys`, `expires`, `avg_ttl` | Adds `subexpiry` |
| Inline request such as `PING` without RESP framing | Protocol error, closes the connection | Runs it |
| Empty or null array as a request | An error reply. The connection stays open | Ignores it |
| Non-bulk argument inside a request | An error reply. The connection stays open | Protocol error, closes the connection |
| Malformed length | `ERR protocol error`, closes the connection | A specific protocol error, closes the connection |

The test found one unintended difference, now fixed. For `SET k v EX abc WAT`, Redis reports the bad option and FerrumDB reported the bad number. FerrumDB now checks all options before it reads the lifetime.

These differences come from other checks or from the design:

- Eviction picks exact victims, while Redis samples. [Eviction differences](eviction.md#differences-from-redis)
- A key is due at its exact deadline. Redis waits until the deadline has passed.
- A SET with a deadline already in the past leaves no key to count. Redis 7.4 counts that key in DBSIZE until something touches it, and Redis 8.12 matches FerrumDB.
- `maxmemory` counts key and value bytes. Redis counts allocated memory.
- The snapshot and journal formats are FerrumDB's own, and SAVE needs `--snapshot-file`.

`redis-cli` 8.12.2 ran PING, SET with EX, GET, TTL, INCR, MGET and INFO against FerrumDB, one command per call and from a piped script. `redis-cli --pipe` failed with a protocol error, and `redis-cli -3` reported that HELLO is unknown and continued with RESP2.

## Command matrix

**Passed** means the [independent client test](../tests/redis_interop.py) sent that command to a local FerrumDB executable with redis-py 8.2.1 in RESP2 mode, on both engines, and checked the indicated behavior. It also checks every command's wrong-argument-count error. Rust tests cover additional boundaries. Coverage is limited to the listed examples and client version.

All commands require a nonempty RESP2 array of bulk strings. Command names and supported options use ASCII case-insensitive matching. Keys are case-sensitive raw bytes. FerrumDB supports string values and one database, db0. A dash in the options column means no optional arguments are accepted.

| Supported syntax | RESP2 success reply | Options or variations | Restrictions and known differences | Independent check |
| --- | --- | --- | --- | --- |
| `PING [message]` | Simple PONG or bulk message | One optional message | No subscription mode | Passed PONG and binary message |
| `ECHO message` | Bulk string | — | Exactly one bulk message | Passed binary echo |
| `SET key value [condition] [expiration]` | Simple OK or null bulk on unmet condition | NX or XX, plus one of EX, PX, EXAT, PXAT or KEEPTTL, in either order | Duplicate options are errors. GET and comparison conditions are unavailable. 16 MiB per value | Passed all five expiration options, conditional writes, repeated and conflicting options, invalid numbers, past deadlines and a 16 MiB value |
| `GET key` | Bulk value or null bulk | — | No other value types | Passed missing, UTF-8 and binary reads |
| `DEL key [key ...]` | Integer removal count | Multiple keys | Duplicate keys remove once. No asynchronous deletion | Passed multiple keys, a miss and a repeated key |
| `EXISTS key [key ...]` | Integer count of present occurrences | Multiple keys | Duplicate hits count separately | Passed duplicate and missing keys |
| `MSET key value [key value ...]` | Simple OK | Multiple complete pairs | Entire batch validated before writing. Last repeated key wins. No MSETNX | Passed multiple pairs including an empty value, and a repeated key |
| `MGET key [key ...]` | Ordered bulk or null array | Multiple keys and repeats | Local 32 MiB encoded reply budget | Passed ordered hits, duplicates, empty and missing values, and the reply budget |
| `INCR key` | Integer result | — | Canonical signed 64-bit integers only | Passed increment, invalid data and overflow recovery |
| `DECR key` | Integer result | — | Checked signed 64-bit subtraction | Passed decrement |
| `INCRBY key increment` | Integer result | Signed decimal operand | No floating point, plus signs or leading zeros | Passed negative increment and eight invalid number forms |
| `DECRBY key decrement` | Integer result | Signed decimal operand | Rejects the minimum signed operand before storage access | Passed negative decrement, the minimum operand and invalid numbers |
| `APPEND key value` | Integer byte length | Empty suffix allowed | Rejects a resulting string over 16 MiB | Passed binary append and the 16 MiB limit |
| `STRLEN key` | Integer byte length | — | Missing and empty both return zero | Passed multibyte UTF-8 |
| `DBSIZE` | Integer physical key count | — | db0 only. No SELECT | Passed populated and empty counts |
| `INFO [section ...]` | Bulk text with CRLF delimiters | SERVER, CLIENTS, MEMORY, STATS, KEYSPACE, PERSISTENCE, DEFAULT, ALL, EVERYTHING, multiple selectors | Six sections. Unknown names ignored. No fabricated Redis version or process memory fields | Passed parsed values, filters, aliases, empty and populated keyspace |
| `EXPIRE key seconds [options]` | Integer 1 or 0 | NX, XX, GT, LT | Signed 64-bit input and checked deadline arithmetic | Passed assignment, each condition, combined conditions, overflow and negative durations |
| `PEXPIRE key milliseconds [options]` | Integer 1 or 0 | Same options as EXPIRE | Applicable nonpositive durations remove the key immediately | Passed assignment, each condition, combined conditions, overflow and immediate removal |
| `TTL key` | Integer seconds, -1 or -2 | Half-second rounding up | FerrumDB treats the exact deadline as expired | Passed live, persistent and missing states |
| `PTTL key` | Integer milliseconds, -1 or -2 | Millisecond precision | Same deadline boundary as TTL | Passed live, persistent and missing states |
| `PERSIST key` | Integer 1 or 0 | Clears a live deadline | Keeps the value and returns 0 if no live deadline exists | Passed removal, repeat and missing-key cases |
| `SAVE` | Simple string OK | No arguments | Synchronous snapshot to the configured path, using the FerrumDB snapshot format | Passed snapshot creation, explicit restore and the error without a configured path |
| `FERRUMDB.COMPACT` | Simple string OK | No arguments | FerrumDB-specific synchronous AOF rewrite | Passed restart after compaction, binary-data recovery and the error without a journal |

## Protocol and limits

- Simultaneous RESP2 connections share a single database, held in memory with [optional persistence](persistence.md). Commands run one at a time, under one mutex by default or in one owner thread with `--engine dedicated`. A complete MSET is visible as a unit, MGET reads a consistent set of values and INFO observes one snapshot. See [concurrency and ordering](concurrency.md).
- A worker replies in request order on its connection. Commands on other connections can run between pipeline entries. Use `transaction=False`. There is no cross-client scheduling guarantee, transaction or rollback. A failed write to the socket can hide a completed mutation from the caller.
- Incoming bulk strings are capped at 16 MiB and complete requests at 32 MiB. The [decoder limits](architecture.md#decoder-limits) also bound lines, arrays, nesting and node count.
- FerrumDB has an independent stored string limit, MGET wire-reply budget, and optional logical dataset budget. `maxmemory` counts stored key and value lengths. The noeviction policy allows non-growing changes and reports a Redis-style OOM error on rejected growth. redis-py maps this reply to `OutOfMemoryError`. [Budget semantics](memory-management.md) The `allkeys-lru`, `allkeys-lfu` and `volatile-ttl` policies evict keys to admit a write. Victims are exact, while Redis samples, and LFU counting and aging use different rules. A write that cannot fit evicts nothing. redis-py checks verify the survivors for each policy. [Differences from Redis](eviction.md#differences-from-redis)
- A valid frame with a command error gets a bounded error and the connection remains usable. Bad framing closes that client after a best-effort error. Unknown command errors omit the supplied name.
- [INFO](https://redis.io/docs/latest/commands/info/) reports FerrumDB-specific measurements. Empty keyspace has the header and no db0 row. `expires` counts all stored deadlines. Due records remain in DBSIZE and INFO until a lazy access or a scheduled batch reclaims them. `avg_ttl=0` appears only when no deadlines exist. STATS includes `expired_keys`, `ferrumdb_lazy_expirations`, `ferrumdb_volatile_keys` and `ferrumdb_persistent_keys`, plus active expiration, cycle, clock error and deadline-index metrics. See [expiration semantics and clock errors](expiration.md). [Counter definitions](architecture.md#when-counters-advance) explain why the snapshot excludes the current INFO command.
- Inline requests, RESP3, authentication, TLS, HELLO, CLIENT, SELECT, MULTI, EXEC, WATCH and replication are unavailable. Future work appears in the [roadmap](../README.md#roadmap).

## SET compatibility details

- FerrumDB rejects duplicate SET options, including repetitions of the same flag or numeric expiry option. Redis's SET parser can accept a repeated flag or use the last operand for a repeated expiry of the same kind. [Redis SET parser](https://github.com/redis/redis/blob/unstable/src/t_string.c#L282-L366)
- FerrumDB treats a stored key as expired at the exact deadline. Redis 7.2 treats it as due after that millisecond. A positive absolute SET deadline in the past still returns OK and leaves the key absent if the write condition passes. [Deadline and accounting details](expiration.md#set-with-expiration)
- A failed required clock sample produces `ERR expiration clock unavailable`. INFO's write and expiration counters describe FerrumDB's own accounting.

## Phase 7E expiration verification

The redis-py checks cover the five expiration commands, all five SET expiration options, and NX, XX, GT and LT behavior on both engines. They include mixed-case and repeated EXPIRE options, incompatible flags, immediate removals and a physical count check on unvisited keys. TTL and PTTL checks use a timing range for live deadlines. [EXPIRE](https://redis.io/docs/latest/commands/expire/) · [PEXPIRE](https://redis.io/docs/latest/commands/pexpire/) · [TTL](https://redis.io/docs/latest/commands/ttl/) · [PTTL](https://redis.io/docs/latest/commands/pttl/) · [PERSIST](https://redis.io/docs/latest/commands/persist/) · [SET](https://redis.io/docs/latest/commands/set/)

FerrumDB accepts repeated identical EXPIRE flags and permits XX with GT or LT. The Redis 7.2 implementation accepts those combinations. FerrumDB rejects repeated SET options. [Redis EXPIRE option implementation](https://github.com/redis/redis/blob/7.2/src/expire.c#L447-L491)

At a deadline equal to the current millisecond, FerrumDB considers the key due. Redis 7.2's lazy lookup uses a strict greater-than check. FerrumDB counts an applicable nonpositive EXPIRE or PEXPIRE as an immediate expiration without incrementing the explicit DEL counter. Redis processes it as an immediate deletion. Physical counts can briefly include due keys, with differences in when the two maintenance policies reclaim them. [Redis lazy boundary and physical count](https://github.com/redis/redis/blob/7.2/src/db.c) · [Redis immediate expiration path](https://github.com/redis/redis/blob/7.2/src/expire.c#L579-L591)

## Active expiration compatibility

FerrumDB uses an ordered deadline index and a fixed interval and batch budget. The time at which a due record disappears from physical counts depends on the schedule, backlog and foreground traffic. Redis uses a different maintenance policy. FerrumDB keeps lazy expiration on keyed access even when active expiration is disabled. Its INFO counters describe FerrumDB's own cleanup and memory accounting. [Configuration and accounting](expiration.md#active-expiration)

## Append-only file compatibility

FerrumDB's version 1 binary journal stores canonical storage effects. Its snapshot format uses checksummed Put frames and a completion footer. Redis AOF and RDB files use different formats. The `always`, `everysec` and `no` labels describe FerrumDB's acknowledgement and synchronization points. Strict recovery is the default, with explicit `truncate-tail` repair available for an incomplete final frame. The 23-command redis-py checks exercise SAVE and FERRUMDB.COMPACT on both engines, plus binary batches and absolute expiration deadlines after restoring each persistence format. [Format and recovery behavior](persistence.md)

## Client limits and local shutdown

A client is one physical TCP connection. Connection pools can consume multiple slots. With the default 128 slots occupied, the listener attempts one nonblocking `-ERR max number of clients reached\r\n` write and closes the excess connection. Delivery is best effort. A driver may report EOF or reset. This implements a subset of Redis behavior with a local permit policy and FerrumDB-specific counters.

`INFO CLIENTS` reports `connected_clients`, `maxclients` and [FerrumDB lifecycle fields](server-lifecycle.md#clients-and-accounting). The client calling INFO occupies a slot. Idle disconnects close the socket. The optional redis-py checks use two pools to verify idle expiry and reconnection on both engines. Use caution retrying mutations after connection loss because a missing reply can follow a successful write.

There is no CLIENT LIST, CLIENT KILL or network SHUTDOWN command. Type `quit` or `shutdown` into the local server terminal only when started with `--interactive`. With AOF enabled, shutdown requests a final file sync.

## Reproduce the Redis comparison

The differential test needs only the Python standard library, a release build of FerrumDB and a `redis-server` executable. It starts both servers itself on free loopback ports with persistence off, uses a temporary directory and stops them. Add `--show` to print every reply.

```bash
cargo build --release
python3 -B tests/redis_differential.py --redis-server /path/to/redis-server
```

## Reproduce the independent check

Use the [isolated environment instructions](testing.md#independent-client-verification). The script starts a private release executable with `--port 0` on 127.0.0.1, reads the assigned port, checks all 23 commands, disconnects and reconnects, verifies cleanup and stops the child process. It never connects to an external Redis server. The ordinary Python demonstrations and tests require only the standard library.

Use `redis.Redis(host="127.0.0.1", port=port, db=0, protocol=2, driver_info=None, decode_responses=False, max_connections=1)` with the verified redis-py version. Each pool has one connection. The original check opens clients in sequence to isolate handshake and reconnect counters. A non-transactional pipeline returned `[True, 42, b"42", 7, 7, 3]` after SET, INCR, GET, APPEND, STRLEN and DBSIZE.

### Concurrent redis-py results

The [separate concurrent check](../tests/redis_concurrency.py) starts another private release binary. With redis-py 8.2.1, ten workers and one coordinator established eleven independent RESP2 connections. Every worker received PONG and read the coordinator's value before the start barrier opened. Exactly one SET NX won, nine returned nil and GET matched the winner. Ten non-transactional pipelines returned all 1,000 INCR results exactly once with a final value of `1000`. Replies were ordered within each connection.

An intentional INCR on non-numeric data yielded one command error and zero protocol errors. Subsequent operations succeeded on that same connection, and the invalid value stayed intact. The coordinator removed fourteen keys. After those clients closed, a fresh connection observed DBSIZE zero. These checks cover correctness for the supported subset. They do not measure throughput or establish production capacity.

### Initialization behavior

With `protocol=2` and `driver_info=None` the first INFO saw zero earlier commands. With the same protocol and default driver metadata, redis-py attempted two optional CLIENT SETINFO calls for the library name and version. FerrumDB recorded two command errors. The client ignored the failures and PING succeeded, consistent with the [Redis CLIENT SETINFO guidance](https://redis.io/docs/latest/commands/client-setinfo/).

The explicit CLIENT SETINFO and HELLO 2 probes both returned unknown-command errors. PING succeeded again. Clients requiring any of these handshakes may fail. The independent results cover redis-py 8.2.1.
