# FerrumDB architecture

## Dataset memory admission

The store reuses its logical key and value totals for `--maxmemory`. The command handler projects growth and commits under the same mutex guard or dedicated owner. MSET checks the final value per binary key before committing any live target changes. A bounded due-key pass can run before an OOM reply. Its independent deletions are recorded separately from the command's atomic AOF frame. [Budget formula and command behavior](memory-management.md)

## Eviction

The LRU and LFU policies keep one slab node per key, linked in access order. LFU has a list for each counter value and ages all counters by joining lists. `volatile-ttl` reads the existing deadline index. A write first proves from running totals that enough bytes can be freed, then selects victims without changing anything, and only then removes them and commits. Evictions share the write's journal frame. [Policies, algorithm and measurements](eviction.md)

## Persistence and recovery

SAVE and FERRUMDB.COMPACT run at the server's database execution boundary. They borrow live entries at one wall-clock sample and stream bounded Put batches. The snapshot codec adds a validated footer and restores into a private store before serving. Journal compaction publishes the same data in existing AOF v1 frames. A stable sidecar lock protects the configured path across replacement, and the owner switches directly to the already-open locked replacement handle. [File layouts, startup precedence and publication](persistence.md#database-snapshots-and-aof-compaction)

The server recovers storage before serving client requests. The mutex guard or dedicated owner controls the store, runtime and optional journal. Storage collects canonical binary effects after the persistence preflight, and the server appends one frame per effectful command or active cycle. Replies leave the execution boundary after the configured acknowledgement step. The same owner handles periodic and final sync. A write, flush or sync failure prevents later execution and begins shutdown. [Format, replay and durability](persistence.md)

Startup validates complete frames in order with the file locked. Explicit tail repair preserves a synchronized backup before truncating at the last valid offset. After replay, the store samples the wall clock and journals the keys due at that sample. Recovery syncs the deletions before publishing the store. [Recovery algorithm and failure boundaries](persistence.md#startup-and-recovery)

## Phase 7D active expiration

Storage keeps the inline deadline and indexes every volatile record in a `BTreeMap<NonZeroU64, BTreeSet<Vec<u8>>>`. Each bucket represents one deadline. The inner set orders binary keys and owns one copy of each indexed key. Changing a deadline moves the copy, and removing a deadline removes its index entry and any empty bucket. Storage keeps the data and index together through exclusive access.

A maintenance cycle samples wall time once and removes at most the configured batch size, beginning with the earliest deadline. Monotonic scheduling caps the frequency and skips missed ticks. Mutex maintenance runs on one server-owned worker. The dedicated owner alternates bounded maintenance with inbox processing. Both stop scheduling at drain and are joined during shutdown. [Expiration design and measurements](expiration.md) · [Execution and shutdown details](concurrency.md)

## Phase 7C atomic SET with expiration

The SET handler validates the value size and parses the entire option suffix into a membership condition and an expiration policy. It converts seconds with checked multiplication. The store resolves a relative deadline against one clock sample inside the existing engine's execution boundary. That sample also controls lazy cleanup and the NX or XX condition. An absolute deadline uses the sample to determine whether the proposal is already due. KEEPTTL and conditional SET need a clock only when the target has a deadline.

A permitted write installs the value and deadline together in one map entry. The original key allocation stays with a live replacement, and the existing byte and volatile-key counters account for the new entry. A valid absolute deadline at or before the sample applies the write and expiration logically. The store removes any live predecessor and skips retaining the new buffers, preserving the historical peak. The ordinary SET path still clears the deadline. Both engines share this code. [Expiration behavior and Redis differences](expiration.md#set-with-expiration)

## Phase 7A internal expiration

Each entry holds an optional absolute Unix millisecond deadline. The [expiration design](expiration.md) covers clock failures, ownership, the lookup lifecycle and accounting. Operations that touch keys sample time at most once under exclusive database access. Keyed reads need a mutable store for lazy reclamation. MGET completes cleanup before borrowing values. Phase 7B exposes EXPIRE, PEXPIRE, TTL, PTTL and PERSIST through this store. Phase 7D also performs bounded cleanup without accessing the due keys.

## Phase 6E bounded server lifecycle

The executable binds a [Server](../src/server.rs) from one validated configuration. The listener owns a [bounded set of worker handles](../src/server/workers.rs). It accepts nonblocking sockets and waits on a condition variable when no connection is pending. Each admitted connection moves a [permit](../src/lifecycle.rs) into its worker. The listener can read lifecycle state without touching either database engine. INFO takes one small copy of the connection counters. The default engine is still mutex.

```mermaid
flowchart LR
    L[Listener] --> A{Admission}
    A -->|Full| R[Best effort error and close]
    A -->|Draining| C[Close]
    A -->|Permit| W[Socket worker]
    W -->|Decoded and admitted| E[Selected execution engine]
    E -->|Owned response| W
    W -->|Exit or unwind| P[Permit drops]
    P --> A
    S[Shutdown handle] --> L
    S --> W
```

See [server lifecycle](server-lifecycle.md) for the command boundary, timeout semantics, counter invariants and shutdown outcomes. Sections below record earlier phases where explicitly labeled.

## Phase 6D execution engines

[The CLI](../src/main.rs) selects a public `server::Engine`. Existing `serve` callers get the mutex. `serve_with_engine` starts one database per invocation and supplies a private `Worker` enum to the common TCP handler. A worker either borrows mutable state under the existing guard or transfers a complete frame to [one database owner](../src/server/dedicated.rs). Only the owner can reach its store and runtime. The same `ServerState::execute` implements the command boundary for both engines.

```mermaid
flowchart LR
    TCP[Socket worker] --> D[Incremental decoder]
    D --> W{Worker}
    W -->|Default| M[Lock shared state]
    W -->|Experimental| Q[Bounded channel]
    Q --> O[Database owner]
    M --> X[ServerState.execute]
    O --> X
    X --> S[Store and Runtime]
    X --> R[Owned response]
    R -->|Direct or one-slot reply| E[Worker encodes and writes]
```

The two branches are alternatives for the lifetime of a server. See [execution engines](execution-engines.md) for event ordering, failure behavior, queue sizing and the matched experiment. Earlier sections below describe the design at each phase.

## Phase 6B measurement boundary

The [network benchmark](network-benchmarks.md) is a separate release executable. A coordinator prepares RESP2 requests and populates a private server. Each load thread owns a persistent connection, a decoder, a batch buffer and a latency vector. Shared request templates are immutable. Scoped threads can borrow those templates until every worker joins. The coordinator releases the workers after warmup, then combines their durations and validates the final counters.

Only the optional `lock-metrics` build adds timestamps around command locking in [the server](../src/server.rs). [Per-worker summaries](../src/server/metrics.rs) are updated after unlock. The benchmark runner joins them by connection and omits setup traffic. The default release path retains the Phase 6A lock, poisoning policy, ownership model and INFO semantics.

## Phase 6A concurrent TCP server

[The server](../src/server.rs) accepts loopback streams and moves each into its own operating-system thread. Each worker owns the socket, a 4 KiB read buffer, an incremental decoder and a reusable output vector. The listener and workers share one `Arc<Mutex<ServerState>>` per call to `serve`. A worker acquires the mutex for a complete command and its accounting. Only one command can execute at a time, while other workers can make progress on network I/O.

```mermaid
flowchart LR
    A["Accept loop"] -->|move socket A| W1["Worker A · decoder and buffers"]
    A -->|move socket B| W2["Worker B · decoder and buffers"]
    W1 -->|complete request| M["One mutex · Store and Runtime"]
    W2 -->|complete request| M
    M -->|owned frame A| R1["A encodes and writes"]
    M -->|owned frame B| R2["B encodes and writes"]
    R1 --> W1
    R2 --> W2
```

The server keeps synchronization out of the protocol, command and storage APIs. Incoming connections and terminal framing errors need short counter updates. The guard never spans a network operation. The [concurrency guide](concurrency.md) illustrates the exact scopes, command ordering, poisoning policy, worker cleanup and limits. See [real TCP tests](../tests/concurrency.rs) and the [concurrent redis-py check](../tests/redis_concurrency.py).

## Phase 5E server observability

FerrumDB exposes a subset of [Redis INFO](https://redis.io/docs/latest/commands/info/) using the same RESP2 bulk-string framing as GET. The [compatibility matrix](compatibility.md) lists the supported syntax and independent client results.

### Runtime ownership and timing

Each call to [server::serve](../src/server.rs) creates one [Runtime](../src/runtime.rs) and one Store before asking for the first connection. Both live in the same shared allocation until the last strong owner drops it. Every server instance starts with fresh counters. Runtime owns the monotonic start instant, command and protocol counters, and a handle to the lifecycle snapshot containing the port and connection counters. Storage owns all key data and mutation statistics. The protocol decoder owns only the current connection's framing state.

The listener binds to loopback. The default is port 6380. With `--port 0` the OS assigns an available port and the executable prints the bound address. The iterator-based server obtains the actual local port from the accepted stream. If the OS cannot supply a local address, INFO omits that field. `Instant` measures elapsed whole seconds from the start of the serve loop, including idle time before the first accept. Days are complete 86,400-second intervals from the same sample. Cargo supplies `ferrumdb_version`. `usize::BITS` and `std::env::consts::OS` report target pointer width and OS. There is no simulated Redis version.

The public `command::execute(request, &mut store)` remains available. Direct callers have no live server context, so INFO includes build and storage data and omits uptime, port and network counters. TCP dispatch calls the crate-private `execute_with_runtime` with an immutable runtime borrow. This prevents formatting code from changing the counters. One detached `StorageStats` snapshot supplies memory, keyspace and mutation fields.

### When counters advance

| Event or field | Definition |
| --- | --- |
| `total_connections_received` | Streams successfully yielded by the accept loop, including the current connection and clients that send no command. A worker creation failure still counts the accepted socket. Skipped accept errors do not count. |
| `total_commands_processed` | Complete top-level RESP2 frames dispatched and finished, including wrong shapes, unsupported commands and other command errors. A pipeline contributes once per completed frame. |
| `ferrumdb_commands_succeeded` | Completed requests returning any non-error frame, including reads, nil results, rejected NX or XX conditions, and INFO. |
| `ferrumdb_command_errors` | Complete requests returning a command error frame. Includes invalid arity, shape, command name, numeric input and policy violations. |
| `ferrumdb_protocol_errors` | One event on a terminal decoder error or EOF with a partial frame. These inputs never enter the command counters. Clean disconnects, accept failures and socket I/O failures do not count. |
| `ferrumdb_successful_writes` | Applied key writes, including each MSET pair, identical overwrites, zero arithmetic adjustments and empty appends. |
| `ferrumdb_successful_deletions` | Explicit removals of live keys. A second DEL of an absent key adds zero. |
| `expired_keys`, `ferrumdb_lazy_expirations` | Total deadline removals and the subset reclaimed by a later keyed operation. |
| `ferrumdb_volatile_keys`, `ferrumdb_persistent_keys` | Physical records with and without a deadline, respectively. |
| `ferrumdb_successful_mutations` | Saturating sum of successful writes and deletions. This counts key-level events. A single command can cause many events. |
| `ferrumdb_failed_mutations` | Storage operations that returned a storage error, such as overflow or nonnumeric stored bytes. Validation failures before storage leave it unchanged. |
| `ferrumdb_rejected_conditional_writes` | SET NX or XX where the precondition was false. These return a null bulk and count as successful command executions. |

The server records a decoded command's outcome **after dispatch and before writing the reply**. INFO sees all earlier completed commands and excludes itself until it returns. The first INFO on a fresh server therefore sees one connection and zero processed commands. The next sees one processed command. A failed socket write cannot remove a completed mutation or double count it as a command error. Before saturation, processed equals succeeded plus command errors. Each event count saturates independently at `u64::MAX`.

For example, `INCR k` on `abc` adds a command error and a failed mutation. `INCRBY k 01` fails operand validation and adds only a command error. An HTTP-style request fails decoding and adds only a protocol error. A pipelined command after malformed framing is never resynchronized.

### INFO selection and wire format

The [formatter](../src/command/info.rs) matches the bulk section arguments as ASCII case-insensitive byte slices. The dispatcher checks every argument type first, even after an ALL selector. Four flags record the union of requested sections. Unknown names, including binary data, never appear in the result. No arguments, DEFAULT, ALL and EVERYTHING all select the four available sections. Unsupported-only requests produce `$0\r\n\r\n`.

The network output order is Server, Clients, Memory, Stats, Keyspace and Persistence. Standalone dispatch omits Clients because it has no live listener. Each heading is `# Name\r\n`. Each field ends with CRLF, and one additional CRLF separates sections. The encoder adds the outer bulk length and terminator. For an empty database, `INFO KEYSPACE` has the exact wire representation `$12\r\n# Keyspace\r\n\r\n`. Otherwise db0 reports physical keys and stored deadlines. Unvisited due records still count. `avg_ttl=0` appears only without deadlines. INFO STATS distinguishes expired and lazy removals from explicit client mutations.

`std::fmt::Write` appends fields into one String. `into_bytes` transfers that allocation into the bulk frame. The encoder then writes the response to its reusable connection buffer. Selection costs O(S) for S section arguments. Request decoding also processes the incoming bytes. Formatting costs O(B) time and space for B report bytes. The fixed field set and bounded numeric widths bound B independently of stored keys, payload lengths and repeated selectors. The storage snapshot and key count take O(1) time and space. No keys or payloads are traversed.

### INFO MEMORY fields

Each row has an exact integer byte measurement and a display companion with `_human` in place of `_bytes`. Display values use bytes or binary units such as KiB and MiB, rounded to two decimals when scaled.

| Exact field | Source or meaning |
| --- | --- |
| `ferrumdb_key_bytes` | Sum of stored key lengths |
| `ferrumdb_value_bytes` | Sum of stored value lengths |
| `ferrumdb_dataset_bytes` | Current logical key and value bytes |
| `ferrumdb_key_capacity_bytes` | Sum of retained key vector capacities |
| `ferrumdb_value_capacity_bytes` | Sum of retained value vector capacities |
| `ferrumdb_buffer_capacity_bytes` | Combined key and value buffer capacities including unused space |
| `ferrumdb_peak_dataset_bytes` | Highest completed logical dataset size since this store started |
| `ferrumdb_max_string_bytes` | Current 16 MiB ceiling per stored string through commands |

For example, one demonstration held 259 key bytes and 20 value bytes. Its 279 logical bytes occupied buffers with 303 bytes of combined capacity. Cleanup reduced both live totals to zero and left a 351-byte logical peak from later writes. Capacity can vary with allocation history. These fields exclude the map, allocator bookkeeping and connection buffers. FerrumDB has no process RSS, fragmentation or allocator measurements. See [accounting details](#phase-4c-memory-accounting).

### Verification and synchronized snapshots

[Unit tests](../src/command/tests/info.rs) check exact bytes, filtering, binary inputs and unchanged storage counters. Runtime tests advance a supplied Instant without sleeping. [TCP tests](../tests/tcp_server.rs) cover ephemeral ports, ordered snapshots, failed reply writes, protocol failures and reconnects. The [optional independent client](../tests/redis_interop.py) checks parsed fields through redis-py and reports optional initialization failures separately.

The worker holds the same mutex while building the INFO payload and recording the command outcome. This puts the snapshot after every preceding completion and before its own. Other workers cannot change key counts, memory statistics or command counters between sections. RESP2 encoding of the owned frame and socket writes follow unlock.

## Phase 5D strings and database size

The [dispatcher](../src/command.rs) continues to accept an owned request and one `&mut Store`. It validates bulk arguments before routing string work to the [string handlers](../src/command/strings.rs). DBSIZE stays in the dispatcher and shares checked key-count conversion with DEL and EXISTS. The three commands return RESP2 integers using checked `usize` to `i64` conversion.

| Syntax | Storage call | Semantics |
| --- | --- | --- |
| [APPEND](https://redis.io/docs/latest/commands/append/) `key value` | `strlen` followed by `append` on acceptance | Return the new byte length. A missing key starts empty. An empty suffix still creates a missing key and records one write. |
| [STRLEN](https://redis.io/docs/latest/commands/strlen/) `key` | `strlen` | Return the stored length in bytes, including embedded NUL and CRLF. Both missing and empty return zero. UTF-8 `é` contributes two bytes and `🦀` contributes four. |
| [DBSIZE](https://redis.io/docs/latest/commands/dbsize/) | `len` | Read the number of physically stored keys. Replacing a value, repeated MSET keys and failed conditions cannot inflate this count. |

A new counter and an empty append to different missing keys increase DBSIZE by two. Deleting one of those keys twice reduces the count by one. `DBSIZE` leaves statistics untouched. `STRLEN` can reclaim a due record. A wrong argument count returns a bounded error such as `-ERR wrong number of arguments for 'append' command\r\n`. A non-bulk argument retains the standard type error.

### Enforcing a stored value limit

`command::MAX_STRING_SIZE` is a FerrumDB policy tied to `protocol::MAX_BULK_SIZE`. These limits currently share a number and apply at different points.

| Boundary | Scope | Effect of excess |
| --- | --- | --- |
| Incoming bulk, 16 MiB | A single payload, including keys and suffixes | Decoder error, connection closes |
| Incoming frame, 32 MiB | One entire request, including RESP2 framing | Decoder error, connection closes |
| Stored string, 16 MiB | Each final value written through the dispatcher | Command error, connection remains usable |
| Encoded MGET response, 32 MiB | Array and bulk headers, nulls, payloads and terminators | [MGET budget error](#mget-response-budget), connection remains usable |
| Total memory | All keys, values, table storage and transient allocations | No current database-wide enforcement |

1. SET checks the incoming value before evaluating NX or XX. A rejected size never records a conditional rejection. MSET checks each value while preparing pairs, even if a later pair would replace it. One invalid pair discards the pending batch. These checks also cover callers that construct frames directly.
2. APPEND borrows the key to read the existing length, then uses `checked_add` with the suffix length. Overflow and results above 16,777,216 bytes return `-ERR string exceeds configured limit\r\n`. Exactly that length succeeds. Integer commands format at most 20 bytes, so their results always fit.
3. A rejected append returns before opening a mutable map entry or reserving space for the combined payload. The decoded input buffers already exist. A live record and its deadline stay unchanged. An expired record may already have been reclaimed. The [standalone storage methods](#arithmetic-and-append) retain their original behavior, including the vector length check.

### Ownership, atomicity and allocation

The command supplies the size check to `append_if`. The length check and append share one expiration observation and exclusive borrow. A valid append uses a length lookup and an entry lookup, plus a deadline check when there are volatile keys. Both engines finish the operation before encoding the result.

For a missing key, the storage entry takes the owned key and suffix vectors. For an existing key, the stored key keeps its allocation. Storage copies suffix bytes into the value vector, reusing spare capacity when available. Growth can allocate a new buffer and move the old payload. Validation never clones the existing bytes. A successful append updates length and actual capacity deltas, observes the completed logical peak and counts one applied write, including empty appends.

Logical dataset size sums stored key and value lengths. Retained vector capacity includes spare bytes, so a 16 MiB string can own more than 16 MiB of allocation. The [accounting model](#phase-4c-memory-accounting) excludes map buckets, allocator overhead and transient buffers. Future memory enforcement will need to define which costs to charge, including possible overlap between old and new buffers during growth.

### Command costs

Let K be the key length, A the suffix length and L the old payload length. Costs assume ordinary hashing, amortized table growth and already-decoded frames. TCP transfer and decoding also process the incoming bytes.

| Operation | Expected work | Payload allocation |
| --- | --- | --- |
| APPEND on a missing key | O(K + 1) | Transfers the owned suffix |
| APPEND with spare capacity | O(K + A + 1) | Reuses the stored vector |
| APPEND requiring growth | O(K + L + A + 1) for that operation | May reallocate and copy L bytes |
| Size rejection | O(K + 1) | No stored buffer growth |
| STRLEN | O(K + 1) | Reads vector metadata without a payload scan or clone |
| DBSIZE | O(1) | Reads map length without traversal |

### Verification

[Command tests](../src/command/tests/strings_and_size.rs) cover direct oversized frames, buffer ownership, exact accounting and small-limit histories. The bounded property tries 1–16 suffixes of 0–32 bytes with limits of 0–64 bytes. The [mixed command model](../tests/command_properties.rs) checks four binary key slots against the actual store and compares fragmented pipelines with sequential execution. The largest generated run of 48 consecutive 128-byte appends produces 6,144 bytes.

The [TCP boundary test](../tests/tcp_server.rs) streams a 16 MiB minus one byte prefix in 16 KiB chunks, appends the last byte and checks every byte returned after an oversized append fails. It then pings the server and deletes the key. Another test sends a bulk declaration one byte over the decoder limit and verifies the next connection can read the original data.

Run `cargo run` and then `python examples/database_client.py` in another terminal. The demo checks the initial key count, verifies appends across connections and removes only its uniquely named keys. The final DBSIZE check assumes other clients leave the database count unchanged. See the [demo instructions](../README.md#try-the-server) and [property test commands](../README.md#command-properties).

## Phase 5C integer commands

The [dispatcher](../src/command.rs) validates the array, command name and bulk-string arguments. The [integer handler](../src/command/integers.rs) identifies the command case-insensitively and checks its exact arity before reading an operand. It moves the binary key vector into a single storage call. A successful result becomes `Frame::Integer(i64)`. Subsequent GET and MGET requests read the stored decimal bytes as bulk strings.

| Syntax | Store method | Example on a fresh key | Wire reply |
| --- | --- | --- | --- |
| [INCR](https://redis.io/docs/latest/commands/incr/) `key` | `incr` | `INCR a` | `:1\r\n` |
| [DECR](https://redis.io/docs/latest/commands/decr/) `key` | `decr` | `DECR b` | `:-1\r\n` |
| [INCRBY](https://redis.io/docs/latest/commands/incrby/) `key increment` | `incr_by` | `INCRBY c -7` | `:-7\r\n` |
| [DECRBY](https://redis.io/docs/latest/commands/decrby/) `key decrement` | `decr_by` | `DECRBY d -7` | `:7\r\n` |

### Validation and compatibility

Both layers use the [same crate-private parser](../src/storage/strings.rs). It accepts the ASCII byte sequence `0` or an optional minus followed by a digit 1–9 and then zero or more digits 0–9. The signed range is `-9223372036854775808` through `9223372036854775807`. An input longer than 20 bytes or with an invalid prefix fails immediately. `from_utf8` borrows the remaining candidate as a string slice and `parse::<i64>` checks all digits and range without allocating a temporary string. This follows the canonical format in Redis's [string2ll](https://github.com/redis/redis/blob/unstable/src/util.c). The RESP2 decoder still handles integer frames separately. An integer frame in an argument position fails the bulk-string check.

Redis's [decrbyCommand](https://github.com/redis/redis/blob/unstable/src/t_string.c) validates the operand and rejects the minimum signed value before negating the decrement for addition. That negation would exceed `i64::MAX`. The handler reproduces the rejection **before storage access**, including for a missing key or a nonnumeric value. After either `SET k -1` or `SET k -9223372036854775808`, `DECRBY k -9223372036854775808` leaves the original bytes intact. Direct `Store::decr_by` uses `checked_sub`, which produces the representable results `i64::MAX` and `0` respectively. `INCRBY` can use the full signed range.

| Failure | Exact response | Storage effect |
| --- | --- | --- |
| Non-bulk key or operand | `-ERR arguments must be bulk strings\r\n` | None |
| Wrong arity, using the lowercase command name | `-ERR wrong number of arguments for 'incr' command\r\n` | None |
| Malformed or out-of-range operand | `-ERR value is not an integer or out of range\r\n` | None |
| DECRBY minimum operand | `-ERR decrement would overflow\r\n` | None |
| Malformed or out-of-range stored bytes | `-ERR value is not an integer or out of range\r\n` | One failed mutation |
| Addition or subtraction outside the signed range | `-ERR increment or decrement would overflow\r\n` | One failed mutation |

### Atomicity and accounting

While holding the server mutex the worker lends the handler exclusive access through `&mut Store`. The [storage helper](#arithmetic-and-append) uses one map entry for the entire read, validation, checked calculation and replacement. A vacant entry supplies zero without installing a placeholder. No other command can observe a partial update. The owned reply lets the borrow end before encoding and socket I/O. The store is volatile and has no recovery log. A lost reply may follow a completed increment, so retrying it can apply the change twice.

Each success, including an adjustment of zero, installs canonical decimal bytes, updates actual vector capacities and logical lengths, counts one successful write and observes the post-write peak. Storage errors preserve all keys, payloads, retained buffer capacities, logical totals and peak. The map can reserve buckets separately during entry lookup. A command validation error preserves every statistic. The command layer owns no counters.

### Integer verification

[Command tests](../src/command/tests/integers.rs) check exact bytes and snapshots before and after errors. [TCP tests](../tests/tcp_server.rs) cover one-byte writes, binary keys, reconnects, both arithmetic pipelines and recovery. For example, `INCR` at the maximum returns an error, a pipelined GET still returns `9223372036854775807` and DECR then succeeds.

The [command model](../tests/command_properties.rs) parses into `i128`, checks the signed 64-bit range and compares the formatted result with the input to decide whether it was canonical. It models the minimum-decrement restriction separately, adds a signed delta in `i128` and checks the result range before updating the reference slot. The mixed pipeline compares replies, contents and accounting after each step. Two focused properties check signed updates and operand rejection. See [reproducible test commands](../README.md#command-properties).

Run `cargo run` and then `python examples/database_client.py` in another terminal. The demo checks a counter across two connections, verifies arithmetic and bulk reads, recovers from errors and removes its temporary keys. See the [client instructions](../README.md#try-the-server) for the RESP2 smoke test and current interoperability limits.

## Phase 5B multi-key commands and conditional writes

The [dispatcher](../src/command.rs) still accepts an owned `Frame` and an exclusive `&mut Store`. It checks the array shape and command name. DEL, EXISTS and MGET share a complete validation pass that borrows every key as a byte slice. The other commands pass a bulk-only check before execution. [String handlers](../src/command/strings.rs) own option parsing, pair construction and reply construction. Only command names and option tokens undergo ASCII case folding. The TCP layer still writes one complete reply at a time.

### Conditional writes and batches

- SET requires a key and a value. The suffix accepts one condition and one expiration policy. A missing key or value is an arity error. A non-bulk argument produces the type error before storage access. Successful writes return `+OK\r\n`. An unmet condition returns `$-1\r\n` and increments the store's rejection counter once. An empty stored value still counts as present. [Redis SET reference](https://redis.io/docs/latest/commands/set/)
- [MSET](https://redis.io/docs/latest/commands/mset/) consumes at least one key-value pair. The handler moves buffers into a temporary vector of complete pairs. An unpaired final key causes the handler to drop the pending pairs. No map mutation occurs on any validation error. One `Store::mset` applies valid pairs in order. Each pair counts as a successful write, the last value for a repeated key wins, and the peak is sampled after the batch. The reply is `+OK\r\n`.
- [MGET](https://redis.io/docs/latest/commands/mget/) requires at least one key. `Store::mget` returns one borrowed result per position. The reply preserves duplicates and uses null bulk strings for misses. An empty value is a present zero-length bulk string. Neither successful reads nor response budget errors change any storage statistic.

**Atomicity here means command-level visibility.** The worker holds the server mutex through validation and the whole MSET batch, or through both MGET passes. Other workers cannot see intermediate pairs or change a value between size calculation and copying. The exclusive store borrow ends before the guard drops. There is no database clone, transaction log, crash recovery or guarantee of rollback after an allocation failure or process termination. A lost reply can follow a successful write.

### MGET response budget

`command::MAX_RESPONSE_SIZE` is a FerrumDB-specific **32 MiB (33,554,432 bytes)** limit per MGET reply. It is independent of `protocol::MAX_FRAME_SIZE`, which limits accepted input frames. An input array still has at most 65,536 elements including its command name. The [encoder's sizing helper](../src/protocol/encoder.rs) computes the exact RESP2 wire size. Let `d(n)` be the number of decimal digits, with `d(0) = 1`.

| Wire component | Encoded bytes |
| --- | ---: |
| Array header for k positions | `1 + d(k) + 2` |
| Present n-byte value | `1 + d(n) + 2 + n + 2` |
| Missing value, `$-1\r\n` | `5` |

For example, two one-byte hits, a miss and an empty value require `4 + 7 + 7 + 5 + 6 = 29` bytes. Repeating a 64 KiB bulk string 512 times requires exactly 32 MiB of payload before framing and therefore exceeds the limit.

The sizing pass visits borrowed lengths. Header digit counts are bounded by the width of `usize`. Checked additions reject overflow and the pass stops at the first excess. Equality with the limit succeeds. The error path returns only `-ERR response exceeds configured limit\r\n` before allocating result payloads or encoding any array bytes. Successful replies clone each present position into an owned frame. The normal encoder writes that frame, and the following pipelined request gets a fresh budget. See the [ordered pipeline example](../README.md#pipeline-example).

Three measurements have different scopes.

1. **Stored dataset** includes retained keys and values once per distinct key. `Store::stats` tracks their logical lengths and vector capacities. Repeated MGET positions do not increase these totals.
2. **Response memory** includes key slices, borrowed result descriptors and, on success, an array of owned frames. Up to roughly 32 MiB of copied payload may coexist with 32 MiB of encoded bytes. Duplicate hits require a copy for each returned position. The output vector can retain spare capacity between replies.
3. **Process memory** also includes the map, decoder and input, allocator overhead, stack and other live allocations. The wire budget provides no process or database memory ceiling.

### Verification and migration

The [batch tests](../src/command/tests/batches.rs) use small internal limits and the production limit. They exercise exact fits, one-byte differences, decimal width changes, overflow, early exit, nulls and duplicates. A generated property compares predicted lengths with the real encoder. TCP tests check oversized reply recovery, fragmentation, cross-client conditions and exact pipeline order.

The dispatcher tests verify both condition outcomes and exercise unknown, conflicting and duplicate options. The TCP pipeline, property model and Python demo use unsupported SET GET for the recoverable syntax error. Missing key or value arguments produce an arity error.

The demonstration reader uses a buffered socket and a fresh wire and node budget for each reply. It accepts nested arrays up to 64 levels, 65,536 elements per array, 100,000 total nodes, 64 KiB of line content, 16 MiB per bulk payload and 32 MiB overall. Both null forms become Python `None`. The [parser tests](../tests/test_database_client.py) also exercise one-byte reads and malformed replies.

## Phase 5A core database commands

By default the executable binds to `127.0.0.1:6380`. Each call to `server::serve` creates one `Store` **before** the accept loop. Each worker borrows it as `&mut Store` for a single command while holding the [server mutex](#phase-6a-concurrent-tcp-server). A disconnect drops the socket, decoder, buffers and worker’s share of ownership. Separate server instances own independent databases, and a restart begins empty.

### Execution and ownership

`command::execute(request: Frame, store: &mut Store) -> Frame` is synchronous and has no socket dependency. The decoder owns the request. It emits a frame only after its last terminator. The dispatcher checks the array shape, bulk-string name, all argument types and command arity before mutation. Command names and the NX and XX option tokens use ASCII case folding. Keys stay binary. Only integer operations interpret stored bytes as decimal text. The [command table](../README.md#supported-commands) gives exact RESP2 examples.

| Request | Storage interaction | Response |
| --- | --- | --- |
| `PING`, `PING message`, `ECHO message` | No database access. A message moves into the reply. | Simple `PONG` or the original bulk string |
| [SET](https://redis.io/docs/latest/commands/set/) `key value` | Move both vectors into `Store::set`. Overwrite drops the previous value and retains the existing equal key. | `+OK\r\n` |
| [GET](https://redis.io/docs/latest/commands/get/) `key` | Borrow by key and clone the stored bytes once into the owned frame on a hit. | Bulk string, `$0\r\n\r\n` for empty or `$-1\r\n` for missing |
| [DEL](https://redis.io/docs/latest/commands/del/) `key [key ...]` | `delete_many` removes each present key once. | Integer count of removals |
| [EXISTS](https://redis.io/docs/latest/commands/exists/) `key [key ...]` | `exists` counts every present occurrence. | Integer count of hits |

For DEL, EXISTS and MGET, the dispatcher builds a temporary vector of borrowed byte slices while validating the entire list. All three require at least one key. A malformed last argument prevents every deletion. The request owns the bytes until the store call finishes. Only slice descriptors are allocated. Counts use `i64::try_from` and are bounded on the wire by at most 65,535 arguments after the name.

The borrow ends before encoding and socket I/O. A GET hit pays O(value length) for its owned response, then the encoder writes the payload into the reusable output buffer. At that point the stored value, response and encoded bytes can coexist. A future borrowed encoding path could avoid the intermediate clone if it finishes before blocking I/O. The [Phase 4D measurements](benchmarks.md) distinguish borrowed lookups from explicit copies. They exclude networking.

SET, MSET, APPEND, DEL and integer operations update the [accounting fields](#phase-4c-memory-accounting) through the existing storage API. DEL counts live removals. GET, MGET, EXISTS and STRLEN may reclaim expired records. DBSIZE, PING and ECHO leave storage statistics unchanged. Syntax errors never reach the conditional storage methods.

### Ordering and failures

With no competing writers, a single write containing `SET user Sarthak`, `GET user`, `EXISTS user`, `DEL user`, `GET user` as five RESP2 arrays yields `+OK\r\n$7\r\nSarthak\r\n:1\r\n:1\r\n$-1\r\n`. Each complete command sees all previous successful mutations. The decoder continues with unconsumed bytes after the reply is written. Workers can execute commands between frames from another pipeline. A pipeline has no transaction or rollback semantics.

A complete command error produces a bounded error and leaves the connection usable. Malformed framing, decoder limits and truncated requests close only the affected connection after a best-effort error. A reset or failed write also ends that connection. An incomplete request cannot execute. **A missing reply does not prove a command failed.** A completed write, deletion or counter update remains effective if the peer disconnects before receiving its reply.

Other clients can run while a worker is waiting for input or sending its response. The executable is localhost-only and unauthenticated. AOF recovery and the logical dataset budget are optional. [Memory admission](memory-management.md)

### Verification

- `src/command/tests.rs` checks exact response frames, error bounds, ownership and byte and event counters.
- `tests/command_properties.rs` builds histories of 1–48 steps with four binary keys, 0–128 payload bytes and up to eight keys per valid multi-key command. It encodes the pipeline, feeds chunks of 1–256 bytes through the incremental decoder, executes each request, encodes the reply and checks its stateless decode against an independent array model. It compares each step with direct execution and checks all modeled keys, logical bytes, value capacities, peak and event counters. Seven focused properties exercise invalid DEL and MSET inputs, ordered single-command equivalence, the conditional-write membership rule, signed arithmetic, invalid operands and binary append histories.
- `tests/tcp_server.rs` checks exact wire replies on ephemeral loopback ports, sequential clients, independent servers, ordered pipelines, fragmentation, a 1 MiB round trip, partial disconnects and unsuccessful writes. Shutting down a server socket's write side forces the reply failure without a reset race. Since the first client cannot receive an acknowledgement, the observer uses bounded INFO probes and accounts for each probe before checking exact totals.
- [Run both Python demos and the RESP2 CLI examples](../README.md#try-the-server) against a local server. The database demo uses unique temporary keys and verifies cleanup. [Command property instructions](../README.md#command-properties) include the extended run.

## Phase 4D storage measurements

The [storage benchmarks](benchmarks.md) exercise the public API from a separate Cargo benchmark target. The fixtures and reference `HashMap` live under `benches/`. Criterion is a development dependency. Production builds contain no benchmark hooks. The Python tools under `benchmarks/` summarize saved samples and render the portable CSV as an offline report.

## Phase 4C memory accounting

Every `Store` owns a private `Accounting` in `src/storage/stats.rs`. The public `Store::stats(&self) -> StorageStats` returns a detached copy of the measurements. A caller can retain that snapshot across later mutations without borrowing the map or changing the counters. See the [usage example](../README.md#storage-statistics) or run `cargo run --example storage_stats`.

### Measured quantities

| Field or method | Definition |
| --- | --- |
| `key_count` | Physical entries from `HashMap::len()`, including due records until removal. |
| `volatile_keys`, `persistent_keys()` | Stored records with deadlines, and the remaining records without deadlines. |
| `expired_keys`, `lazy_expirations` | Deadline removals and the subset due to later accesses. |
| `map_capacity` | Current `HashMap::capacity()` in entries. The difference from `key_count` is spare entry capacity, with no byte conversion. |
| `key_bytes`, `value_bytes` | Sums of lengths of stored key and payload vectors respectively, including zero-length buffers. |
| `dataset_bytes()` | `key_bytes + value_bytes`. |
| `peak_dataset_bytes` | Maximum logical dataset size observed after a public call since construction. Each batch contributes its final state only. |
| `key_capacity_bytes`, `value_capacity_bytes` | Sums of actual `Vec<u8>::capacity()` values for retained keys and payloads respectively. |
| `buffer_capacity_bytes()` | `key_capacity_bytes + value_capacity_bytes`. |
| `spare_capacity_bytes()` | `buffer_capacity_bytes() - dataset_bytes()`, the unused space in the owned byte vectors. |
| `successful_writes` | Applied key writes, including identical replacements, zero deltas, empty appends and duplicate pairs in `mset`. |
| `successful_deletions` | Explicit removals, including via `delete_many` and `clear`. Expiration is counted separately. |
| `rejected_conditional_writes` | Number of NX and XX requests whose conditions failed. |
| `failed_mutations` | Number of returned `StorageError` results, including invalid integers and arithmetic or append length overflow. |

Byte totals use `usize`. Each live, nonzero-capacity byte vector owns a disjoint allocation within the address space. Their combined addressable byte count fits `usize`. Replacement subtracts the old contribution before adding the new one. Historical peak is a maximum of these exact totals. Each event counter instead uses saturating `u64` addition because cumulative activity can exceed the number of addressable bytes. A new store starts with zero history.

### Update rules

| Mutation | Incremental work |
| --- | --- |
| New key | `write_entry` inserts through a [vacant slot](https://doc.rust-lang.org/std/collections/hash_map/struct.VacantEntry.html#method.insert_entry) and reads the installed key and value. Add both lengths and capacities, then count one write. |
| Overwrite | An [occupied slot](https://doc.rust-lang.org/std/collections/hash_map/struct.OccupiedEntry.html#method.insert) retains the original key. Replace only the value contribution. A discarded equal key can have a very different capacity. |
| Conditional write | NX uses the vacant path. XX mutates the existing value via `get_mut`. A rejection counts once and preserves live entries. Expiration can reduce retained bytes before evaluating the condition. |
| `mset` | Each pair takes the same per-key path. Sample the peak once after the loop. An intermediate oversized value later replaced in that batch cannot raise the historical peak. |
| Counters | Validate syntax and compute the checked result before writing. Measure the formatted decimal vector, including its actual capacity. Wrappers delegate the write or failure count to one helper. |
| `append` | Move a missing key's suffix into storage. For an existing key, check length, capture the old length and capacity, extend, then capture both again. No growth factor is assumed. |
| `delete` and `delete_many` | [remove_entry](https://doc.rust-lang.org/std/collections/struct.HashMap.html#method.remove_entry) returns the exact stored key and payload. Subtract both and count one deletion per hit. Missing and already removed keys contribute nothing. |
| `clear` | Capture the previous length, clear the map, reset the four live byte sums and add that length to deletions. Preserve peak and all prior events. Map capacity can remain allocated. |
| Errors and reads | A storage error increments failures. Keyed reads and rejected writes can reclaim due records. `stats` never triggers cleanup. |

A failed operation can still affect table capacity, so each snapshot queries the map directly. Returned old or removed values stop contributing as soon as ownership leaves the store, even when the caller retains them. The snapshot never counts transient input pairs or lookup buffers.

### Invariants and verification

Each side's length sum is at most its capacity sum. Combined spare space is nonnegative, peak is at least the current dataset, and map capacity covers the current key count. An empty store has zero logical bytes and zero retained vector capacity, even after a large clear.

`src/storage/stats/tests.rs` is compiled only for tests. It independently scans the map and sums lengths and capacities after every generated action. A separate model holds optional payloads for four distinct binary keys, predicts conditional and arithmetic outcomes, and computes the peak from the completed logical state. Generated histories contain 1–64 operations. A second property varies capacities on repeated equal binary keys. Deterministic tests cover growth, deletion, reinsertion, large replacements and saturated event counters. See [test commands](../README.md#storage-tests).

### Cost and boundaries

Snapshots take O(1) time and space without allocation. Each individual mutation adds O(1) accounting work without another lookup, key clone or payload copy. Batch accounting scales with the number of supplied positions. Clearing resets the counters in O(1) beyond the map's own clearing and drop costs. There is no per-entry accounting field.

On the tested x86-64 Windows build, `size_of` measured 72 bytes for accounting (five `usize` and four `u64` fields), 48 bytes for the map field, 120 bytes for `Store` and 88 bytes for a separate snapshot. These are inline sizes for this target. Logical bytes and buffer capacities exclude map buckets, allocator metadata, fragmentation, stack usage and process RSS.

The optional budget uses the logical length measurements. Retained capacity and temporary allocations are outside that projection. [Memory budget enforcement](memory-management.md)

## Phase 4B extended storage

The public API remains `ferrumdb::storage::{Store, Value}` with a new `StorageError` export. `src/storage.rs` owns the map, conditional writes and batches. Its private `storage/strings.rs` submodule groups string operations, integer parsing and errors. Both modules implement methods on the same store. The TCP dispatcher exposes a [subset of these methods](../README.md#supported-commands). The [library examples](../README.md#extended-storage-operations) run without a server.

### Conditions and batches

- `set_if_absent(key, value)` uses a vacant map entry. `set_if_present(key, value)` uses a single mutable lookup. These [SET NX and XX](https://redis.io/docs/latest/commands/set/) conditions return a Boolean, including true when a permitted write stores equal bytes. Both consume the owned inputs. Failed conditions drop the candidates and leave the old state intact.
- `mget(&keys)` returns `Vec<Option<&Value>>`. Each position corresponds to one requested key, including repeated keys and missing values. The references borrow the store and outlive temporary lookup slices if needed.
- `mset(pairs)` consumes a vector of complete owned pairs. Writes follow input order, so a later pair replaces an earlier value for the same key. The dispatcher validates all arguments before making this call. The storage method has no remaining recoverable validation step.
- With `a` and `b` present, `exists` on `[a, a, missing, b]` returns 3. `delete_many` on that list returns 2 because the second removal of `a` misses. Both take borrowed keys. Empty batches produce empty results, zero counts or no changes.

See the Redis references for [MGET](https://redis.io/docs/latest/commands/mget/), [MSET](https://redis.io/docs/latest/commands/mset/), [EXISTS](https://redis.io/docs/latest/commands/exists/) and [DEL](https://redis.io/docs/latest/commands/del/). Empty batches are an internal library convenience.

### Arithmetic and append

`incr` and `decr` delegate to `incr_by` and `decr_by` with one. The helper looks up the entry once, treating absence as zero without creating a placeholder. It accepts exactly `0` or an optional minus followed by a nonzero digit and zero or more ASCII digits, within the signed 64-bit range. A canonical value needs at most 20 bytes. This grammar rejects plus signs, leading zeros, negative zero, whitespace, embedded NUL, fractions, non-ASCII digits and invalid UTF-8. RESP2 integer headers have a different grammar and keep their own parser.

Invalid or out-of-range stored bytes produce `InvalidInteger`. A valid starting integer whose result is out of range produces `IntegerOverflow`. The helper checks addition or subtraction before writing canonical decimal bytes. Subtraction uses `checked_sub` directly. Subtracting `i64::MIN` from itself yields zero. Subtracting it from a missing key overflows and leaves that key absent. See [INCR](https://redis.io/docs/latest/commands/incr/), [DECR](https://redis.io/docs/latest/commands/decr/), [INCRBY](https://redis.io/docs/latest/commands/incrby/) and [DECRBY](https://redis.io/docs/latest/commands/decrby/).

`append` moves the incoming vector into a missing key, even for zero bytes. For a present key it checks the length sum and Rust's `isize::MAX` byte allocation bound before extending the existing vector. An unrepresentable result returns `LengthOverflow`. No RESP2 bulk limit applies. `strlen` reads the byte count without copying. Missing and empty strings both return zero. Use `contains_key` to distinguish them. See [APPEND](https://redis.io/docs/latest/commands/append/) and [STRLEN](https://redis.io/docs/latest/commands/strlen/).

### Operation guarantees

Each mutating call holds one exclusive `&mut Store` for the entire operation. Other safe callers cannot observe intermediate pairs or interleave a write between a condition and its update. Every returned storage error leaves keys and values unchanged. Errors use fixed messages without client bytes. Internal capacity can change independently of logical state.

The server synchronizes access across the complete command, including any additional reads and writes. Exclusive borrowing alone supplies no scheduling or cross-thread synchronization. There is no allocation-failure rollback, crash recovery or durable transaction. Future memory limits should check projected growth, spare capacity and temporary allocation costs before committing an append. The current library has no configurable memory policy.

### Cost of extended operations

K is the key byte length, B the number of batch positions, H the sum of their key lengths including duplicates, A the appended byte count and L the previous payload length. Expected costs assume ordinary collision rates. Insertions include amortized table growth for comparable key lengths. See [base lookup costs](#lookup-and-cost) for rehashing and resizing. Inputs are already owned or borrowed by the caller.

| Methods | Expected work | Allocation and ownership |
| --- | --- | --- |
| `set_if_absent`, `set_if_present` | O(K + 1) | Move accepted values. Release rejected inputs or replaced values. New keys may grow the table. |
| `mget` | O(B + H) | One O(B) result vector of optional borrows, no payload clones. |
| `mset` | Amortized O(B + H) | Consumes the pair vector. Moves payloads, drops old entries and may grow the table. |
| `delete_many` | O(B + H) plus deallocation | Drops removed keys and values. No deduplication set. |
| `exists` | O(B + H) | Returns a count with constant extra space. |
| `incr`, `decr`, `incr_by`, `decr_by` | O(K + 1) with at most 20 input and output bytes | A successful result owns the decimal formatting buffer. Repeated updates could reuse that buffer if future measurements justify it. |
| `append` | Missing O(K + 1), present amortized O(K + A + 1) | Reuses spare capacity. A growth step can copy L previous bytes in addition to A incoming bytes. |
| `strlen` | O(K + 1) | Reads the vector length without scanning the payload. |

## Phase 4A in-memory storage

`src/storage.rs` exposes `Store` and `Value` as a standalone library. Storage has no dependency on sockets, commands or RESP2. A database value can outlive its request, and protocol types such as an error reply have no place in stored data.

### Data model and ownership

`Store::new()` and `Store::default()` create an empty `HashMap<Vec<u8>, Entry>` using the standard hasher. The private `Entry` owns one `Value` and one `Option<NonZeroU64>` deadline. Its only current variant, `Value::String(Vec<u8>)`, stores bytes without text conversion. Both keys and values can be empty, contain delimiters or hold invalid UTF-8. Key comparisons include every byte and distinguish case.

| Operation | Ownership and result |
| --- | --- |
| `set(key, value)` | Takes both vectors by value. A new key returns `None`. An overwrite keeps the original equal key, drops the incoming duplicate key and returns the old value without changing the count. |
| `get(key)` | Accepts a byte slice and returns `Option<&Value>`. A present empty string returns `Some` containing a reference to the empty value. Absence is `None`. |
| `delete(key)` | Drops the stored key and returns ownership of the value, or `None` if absent. |
| `contains_key(key)` | Checks for a matching key without copying its payload. |
| `len()` and `is_empty()` | Report the logical number of keys and whether it is zero. |
| `clear()` | Drops every entry and retains the map allocation for reuse. |

See the [compiling storage example](../README.md#use-the-storage-library). The effective signature of `get` is `fn get<'a>(&'a mut self, key: &[u8]) -> Option<&'a Value>`. The slice may expire before the result. The store must remain alive, and Rust prevents a mutable borrow of the store while the returned reference is still in use. Replaced and removed values can outlive the store.

### Lookup and cost

`Vec<u8>` implements [Borrow](https://doc.rust-lang.org/std/borrow/trait.Borrow.html) for `[u8]`. Their hash and equality behavior agree. The map can hash a borrowed slice and compare candidate keys directly, without creating a temporary vector. Collisions can require more comparisons. Only matching bytes identify a key. No behavior relies on iteration order.

Let K be the key length, N the number of entries and C the table capacity. The [standard collection costs](https://doc.rust-lang.org/std/collections/index.html#performance) describe expected table work. Hashing costs O(K), and comparing two equal-length keys can examine all K bytes.

| Operation | Expected cost and additional work |
| --- | --- |
| `get`, `contains_key` | O(K + 1) with an expected constant number of probes. No traversal of the value. |
| `set` | Expected amortized O(K + 1) for already owned inputs of comparable key lengths. Growth can allocate a larger table, move N entries and rehash their key bytes. Preparing the input vectors costs extra. |
| `delete` | Expected O(K + 1) plus releasing the removed key allocation. The caller controls when the value is dropped. |
| `len`, `is_empty` | O(1). |
| `clear` | Budget for O(C) table work plus dropping N keys and values. Actual work can vary with occupancy and the implementation. |

These lookup estimates assume ordinary collision rates. A single operation can cost more. Moving a vector transfers its descriptor. Its payload bytes stay in their existing allocation.

### Memory and extension points

Memory includes table capacity, bookkeeping, key and value descriptors, and each vector's allocated capacity including spare bytes. Old and new payloads may coexist during replacement. Dropping an owned byte vector releases its buffer to the allocator. [Removing entries or clearing the map](https://doc.rust-lang.org/std/collections/struct.HashMap.html#method.clear) does not imply that the table shrinks or that the operating system reclaims memory immediately. Dropping the store also releases its table.

The standalone store has no enforced size limit or synchronization. The server owns the optional journal. The command layer enforces its own [value limit](#enforcing-a-stored-value-limit) independently of decoder limits. The command layer borrows the store for each request. New data types can extend `Value`, and eviction metadata could join the existing deadline in `Entry`.

### Storage verification

Unit tests check buffer ownership, reuse and length bounds without huge allocations. Public API tests exercise the original store, the extended operations, growth to 10,000 keys, integer boundaries and large binary payloads.

Twelve properties include mixed histories of 1–48 operations over four reusable binary key slots. Inputs have 0–32 key bytes and 0–256 payload bytes, with up to six pairs per write batch or eight keys per read, deletion or existence check. Appends can produce longer values. A linear vector model checks the return value, count, emptiness, membership and every candidate key after each operation, including failures. The model validates decimal text by parsing to `i128`, checking `i64` range and comparing the formatted bytes. It computes results in `i128` before checking the output range. [Run or replay the tests](../README.md#storage-tests) with a fixed seed. These bounded samples cannot establish correctness for every history.

## Phase 3E RESP2 over TCP

FerrumDB serves a subset of [RESP2](https://redis.io/docs/latest/develop/reference/protocol-spec/) on `127.0.0.1:6380`. See the [client examples](../README.md#try-the-server) for `redis-cli -2` and `python examples/resp2_client.py`. Inline commands and RESP3 are unsupported.

### Connection lifecycle

1. `src/main.rs` prints the version banner. `--version` exits immediately. Otherwise the process binds the listener and prints the address only on success. A bind failure reports the address and OS error.
2. `Server::run` creates the selected engine once. For each accepted stream it records the port and connection count. Only an admitted connection starts a worker with a permit and engine handle. A spawn failure closes that connection. Interrupted accepts and peers lost in the queue are skipped. Other listener errors reach the entry point.
3. Each worker calls `handle_connection`, which creates an `IncrementalDecoder`, a 4096-byte read buffer and a reusable output vector. It retries interrupted reads. A positive read supplies only the new bytes to `feed`.
4. Each successful feed advances the borrowed slice by exactly the consumed count. A zero or out-of-range count ends the connection defensively. A partial request stays in the decoder, even across a split CRLF or binary payload.
5. For each completed frame that passes the drain check, `ServerState::execute` invokes `command::execute_with_runtime` and records the outcome on the selected engine. The worker appends the encoded reply to its output buffer and continues with the remaining suffix. It sends the buffer once the received bytes are used up, or earlier when 64 KiB is waiting. Replies stay in order, and the buffer is always sent before the next read, so a partial second request never delays a complete first reply. [Why replies are grouped](performance.md#grouped-pipeline-replies)
6. Outside shutdown, a zero-byte read calls `finish()`. Clean EOF sends nothing further. A client that has closed only its sending half can still read replies and any truncation error. Returning drops the stream and its connection-local state. The listener accepts other clients independently.

### Commands and failure handling

`src/command.rs` accepts a nonempty array of bulk strings. It compares the name with `eq_ignore_ascii_case` on bytes and consumes the array by value. It does not use sockets. The protocol module knows nothing about commands.

| Request | Reply |
| --- | --- |
| [PING](https://redis.io/docs/latest/commands/ping/) | `+PONG\r\n` |
| `PING hello` | `$5\r\nhello\r\n` |
| [ECHO](https://redis.io/docs/latest/commands/echo/) `hello` | `$5\r\nhello\r\n` |

For example, `*1\r\n$4\r\nPING\r\n` immediately followed by `*2\r\n$4\r\nECHO\r\n$2\r\nhi\r\n` produces `+PONG\r\n$2\r\nhi\r\n`. TCP can split either stream at any byte.

| Category | Action |
| --- | --- |
| Complete frame with wrong shape, non-bulk arguments, unknown name or wrong arity | Send one fixed `-ERR` line and continue at the known boundary. No client bytes enter the error text. |
| Malformed input or decoder limit exceeded | Attempt `-ERR protocol error\r\n` and close. The parser cannot identify a safe restart boundary. |
| EOF during a frame | Attempt `-ERR truncated request\r\n` and close. |
| Read, encoding or write failure | End this connection and log the diagnostic. The listener continues independently. A disconnected peer may never receive an error response. |

### Connection-local buffers and limits

The server borrows the receive slice only during a feed. The decoder owns partial payloads and completed child frames under the [six decoder limits](#decoder-limits). `PING message` and `ECHO message` move the original bulk vector into the reply. Encoding copies the bytes into the output vector once. The server drops the reply before the send. The output buffer holds less than 64 KiB plus one encoded reply. A single bulk reply can carry 16 MiB plus 13 framing bytes. The [MGET response budget](#mget-response-budget) applies to complete arrays. Vector capacity may exceed logical length and remains available for reuse until disconnect. A large request and its encoded reply can coexist in memory.

The database outlives individual connections. Phase 6E bounds worker count and response writes. Idle reads can occupy a slot indefinitely with the default disabled idle timeout. Worker stacks, reply buffers and partially decoded requests can accumulate across connections.

### Verification

Command unit tests exercise the dispatcher without TCP. `tests/tcp_server.rs` queues clients on ephemeral loopback ports, bounds accepts and sets read and write deadlines on both ends. Scoped test threads join on return. The large pipeline test drains replies while writing. Tests compare exact bytes across arbitrary short reads. The Python example checks persistent exchanges and a half-closed pipeline against the executable.

## Phase 3D protocol testing

Unit tests check internal budgets and operation counts. Integration tests exercise the public codec with exact wire examples, malformed fragments and maximum-size fixtures. The additional `resp2_properties` integration target uses `proptest` as a development dependency to check invariants across generated inputs. All generated cases use in-memory slices and owned frames.

`tests/common/mod.rs` generates all seven variants. It chooses each array's width before dividing its remaining node budget among the children. Each frame has at most six array levels, eight children per array, 48 nodes and 8 KiB on the wire. Text excludes CR and LF. Bulk strings can contain arbitrary bytes, with a 4 KiB cap and smaller allowances inside large trees. The strategies deliberately sample empty and null values, Unicode, integer extremes and binary delimiters.

| Property | What must hold |
| --- | --- |
| Round trip | The stateless decoder returns the original value and consumes the full encoding. |
| Decoder equivalence | Both decoders agree on values and lengths. The incremental decoder ends idle. |
| Fragmentation | Whole, bytewise, fixed, uneven and randomly split input yield the same frame. Nested fixtures force splits inside UTF-8, CRLF and binary payloads. |
| Pipelining | Two to eight frames retain their order and exact boundaries. Each feed consumes only the available prefix through the next boundary. |
| Determinism | Repeated encoding preserves the value, prior output bytes and the result after clearing the buffer. |
| Binary preservation | An independently built length header, raw payload and CRLF match the encoding. Both decoders preserve every byte. |
| Lifecycle | Empty feeds, EOF, truncation, failed state, reset and reuse follow the documented contract. |

The pipeline test records end offsets during encoding and checks each decoder against them. This catches byte-count errors even when both decoders return equal values. Existing full-size tests check budget exhaustion and renewal across frames.

Each property runs 256 generated cases by default. Shrinking searches for a simpler failing input, for example by dropping children or shortening a payload. Saved seeds replay before fresh cases. Follow the [rerun instructions](../README.md#generated-protocol-tests) for single properties and extended verification. Bounded samples leave combinations unexplored, and shared implementation assumptions can affect both decoders. Exact-byte and boundary tests provide independent checks.

## Phase 3C incremental RESP2 decoding

The library offers two parsing strategies. Use `decode(&input)` when the caller already retains a contiguous frame or needs to retry the same bytes. Use one `IncrementalDecoder` per fragmented stream to retain parsing progress between calls. The independent stateless implementation provides a reference for differential tests. Both paths use the same `Frame`, `ProtocolError`, prefix checks, UTF-8 width calculation and [decoder limits](#decoder-limits).

### Lifecycle and byte ownership

`new()` and `Default` start at an idle boundary. Each `feed(&[u8])` borrows new bytes for that call. On success, the consumed count refers only to that slice. A nonempty slice always advances. An incomplete result consumes the full slice, and an empty slice returns `(0, None)`. On completion, process the returned frame and feed any suffix again. The decoder retains no references to the caller's buffer. See the [working example](../README.md#decode-fragmented-input).

| State | Work and transition |
| --- | --- |
| `Type` | Validate one prefix and start a line. At least one pending array means the next value is a child. |
| `Line` | Consume text or accumulate checked decimal digits. CR ends the header content. Bare LF is invalid. |
| `LineLf` | Require LF, then emit a scalar, begin a bulk payload or open an array. |
| `Bulk` | Copy the largest available payload slice up to the remaining length. Embedded CRLF is data. |
| `BulkCr`, `BulkLf` | Check the two payload terminator bytes independently, then move the byte vector into a frame. |
| `Failed` | Reject further input and EOF checks with `DecoderFailed` until reset. |

`is_idle()` requires both the type state and an empty array stack. `finish()` checks EOF without consuming bytes. A clean boundary succeeds. EOF in any unfinished state produces `TruncatedFrame` and enters the failed state. A malformed frame or exhausted budget also enters that state, returning the original typed error on the failing call. An error carries no consumed count. `reset()` explicitly drops partial allocations and restores the initial state and budgets. Never assume the remaining bytes after an error start a valid frame.

### Stack and budgets

Each nonempty array pushes its expected count and an initially empty vector. A completed child moves into the top vector once. A full vector moves into an array frame and the decoder repeats the attachment up the stack until it reaches an unfinished parent or returns the root. Empty arrays count toward depth and finish immediately. A null array is a leaf, even at depth 64.

The root occupies one of 100,000 nodes. Array declarations debit all direct children from the shared node budget. Every wire byte, including delimiters, debits the 32 MiB frame budget. Opening an array sets aside three bytes per pending sibling, the length of `+\r\n`. Starting the next child releases its allowance. The parser checks minimum completion costs while digits arrive, including the 16 MiB bulk limit, 65,536 direct children and room for terminators. Completing a root renews both budgets before the next pipelined value.

### Work and memory

Signed numbers accumulate digit by digit, including the negative range down to `i64::MIN`. Text is limited to 64 KiB of content. Validated text stays in a `String`. Only the current UTF-8 sequence, at most four bytes, can be rechecked. Bulk storage grows with received bytes. No allocation reserves a declared bulk size or child count in advance. `mem::take` transfers strings and vectors into completed frames.

For N supplied bytes and V completed values, byte processing and amortized vector growth take O(N + V) work. Each child attaches once and each array is pushed and popped once. Since V is bounded by the wire bytes, total work is amortized O(N) across nonempty feeds. Each extra empty call costs O(1). Owned data occupies O(P + V) space for P payload bytes, plus O(D) explicit stack space for depth D. Allocator capacity can exceed logical length. A failed decoder retains partial allocations until reset or drop. The decoder materializes complete values and copies received payload bytes into their owned storage.

Unit tests count consumed bytes, line updates, and child attachments. Integration tests compare decoded values and consumed lengths against the reference across splits. With multiple faults, the incremental path can reject an earlier byte before seeing a later malformed delimiter or numeric overflow. Tests compare exact error categories on unambiguous inputs and acceptance on arbitrary byte combinations.

### Fragmented-array experiment

Run `cargo run --release --example fragmented_array`. This local run used Rust 1.100.1, x86-64 MSVC, Windows 11 build 26300 and a 12th Gen Intel Core i5-12450H. Each fixture is a RESP2 array of repeated `:1\r\n` integers. Both paths receive the same sequence of 16-byte increments, including the final short chunk. The stateless path borrows growing prefixes. The incremental path feeds new slices only. Both check total consumption and produce the expected array before timing.

| Elements | Wire bytes | Stateless median (µs) | Incremental median (µs) | Ratio |
| ---: | ---: | ---: | ---: | ---: |
| 100 | 406 | 44.460 | 2.680 | 16.59× |
| 500 | 2,006 | 937.000 | 11.740 | 79.81× |
| 1,000 | 4,007 | 3,667.220 | 22.740 | 161.27× |
| 2,000 | 8,007 | 16,462.720 | 50.660 | 324.96× |

The example alternates measurement order and uses three warmup rounds and eleven measured rounds per size. Each sample is the elapsed time for five complete parses divided by five, including output destruction. The table reports the median per path and their ratio. `black_box` keeps inputs and outputs observable to the optimizer. Fixture construction is outside the timer. Results depend on scheduling, CPU frequency, compiler, payload shape and fragment size. This workload emphasizes repeated parsing of earlier siblings. It excludes networking, Redis, and command execution.

## Phase 3B RESP2 decoding

`src/protocol/decoder.rs` implements `decode(input: &[u8]) -> Result<Option<(Frame, usize)>, ProtocolError>`. It shares the encoder's owned `Frame` type and nesting limit. `src/protocol/error.rs` implements typed errors, `Display`, and `std::error::Error`. The decoder has no socket dependencies.

### Reading one frame

1. Each call creates a cursor over borrowed bytes. The prefix selects the value type. A bounded scan finds the first CR or LF. A final CR can be completed by LF. A bare LF or CR followed by another byte is malformed.
2. The parser checks partial headers before requesting more data. For example, `:123\r` can still finish, while `:abc` already fails. Simple strings and error messages must fit Rust's UTF-8 `String` representation. A partial code point can continue only while the line is open and enough space remains.
3. Integers accept an optional sign and decimal digits in the `i64` range. Bulk and array lengths accept unsigned digits or exactly `-1` for null. Numeric parsing borrows the header. Checked offsets account for headers, payloads, and CRLF before copying a complete bulk payload. Payload bytes bypass text and delimiter scanning.
4. An array charges its declared child count against a shared node budget. It reserves three wire bytes for each pending sibling, the minimum encoding of an empty simple string. The parser descends one child at a time and grows the vector only after successfully decoding a child. Nested declarations cannot spend a sibling's budget.
5. A successful call returns an owned value and the exact positive cursor position. For `b"+OK\r\n:1\r\n"`, the first call consumes five bytes. Calling `decode(&input[5..])` consumes the remaining four. A malformed trailing frame affects only the next call.

On `Ok(None)`, keep the original undecoded slice and retry after appending bytes. On `Err(ProtocolError)`, handle the specific failure without waiting for more input. Diagnostics expose the failure category and applicable bound or prefix byte. The wire format follows the [Redis protocol specification](https://redis.io/docs/latest/develop/reference/protocol-spec/).

### Decoder limits

These are FerrumDB policy choices. The encoder shares only the array depth limit.

| Constant | Inclusive maximum | Purpose |
| --- | ---: | --- |
| `MAX_ARRAY_DEPTH` | 64 | Bound recursion. Empty arrays count, null arrays are leaves. |
| `MAX_BULK_SIZE` | 16 MiB | Bound each binary payload copy. |
| `MAX_ARRAY_ELEMENTS` | 65,536 | Bound immediate children per array. |
| `MAX_FRAME_SIZE` | 32 MiB | Bound all wire bytes through the first frame's final delimiter. |
| `MAX_LINE_LENGTH` | 64 KiB | Bound each header scan, excluding the prefix and CRLF. |
| `MAX_FRAME_NODES` | 100,000 | Bound aggregate values, including the root, arrays, and nulls. |

### Ownership and cost

The cursor borrows input for one call. Complete text and bulk values own their bytes so the caller can reuse its receive buffer. No array reserves capacity from an unverified count. Completed children of an unfinished or rejected array are dropped when the call returns.

For B bytes examined or copied and N visited values, a call takes O(B + N) time and O(D) auxiliary stack space at array depth D. Owned values require O(P + N) space for P payload bytes and the tree, including partially built arrays. The wire limit bounds encoded size. Heap usage also includes vector capacity, frame metadata, and allocator overhead.

The stateless decoder retains no state across calls. Resubmitting a growing incomplete line or array one byte at a time can take quadratic total work. The incremental API addresses that cost by retaining each stream's partial values.

## Phase 3A RESP2 encoding

The encoder works entirely in memory. The server supplies a reusable output vector for each connection.

| File | Responsibility |
| --- | --- |
| `src/protocol/mod.rs` | Export the frame type, codec functions, errors, and limits while keeping implementation modules private. |
| `src/protocol/frame.rs` | Define owned RESP2 values without references to connections or commands. |
| `src/protocol/encoder.rs` | Validate a complete frame and append its wire representation to the caller's buffer. |
| `tests/resp2_encoder.rs` | Compare exact bytes and verify errors, nesting boundaries, and buffer reuse. |

### Frame ownership and wire format

`Frame` owns its contents. Simple strings and error messages use UTF-8 `String` values with the `+` and `-` prefixes. Integers use `i64` and the `:` prefix. Each of these encodings ends in CRLF.

A bulk string owns a `Vec<u8>`. Its `$` header contains the byte length, followed by CRLF, the unmodified payload, and a final CRLF. Embedded delimiters, null bytes, and invalid UTF-8 are ordinary payload data. An array owns a `Vec<Frame>`, so its children can include other arrays without making the enum infinitely large. The `*` header gives the immediate element count, followed by CRLF and the encoded children in order.

`NullBulkString` and `NullArray` carry no payload and encode as `$-1\r\n` and `*-1\r\n`. Empty bulk strings (`$0\r\n\r\n`) and empty arrays (`*0\r\n`) represent present values. See the [Redis protocol specification](https://redis.io/docs/latest/develop/reference/protocol-spec/) for the wire format.

### Validation and output

1. `encode` borrows the frame and takes an exclusive mutable borrow of the destination `Vec<u8>`. Validation visits the tree before any output is written. CR or LF in a simple string or error message, or excessive nesting, returns `io::ErrorKind::InvalidInput` with a diagnostic. Even a failure in the last child preserves the previous bytes and capacity.
2. Each `Frame::Array` counts as one nesting level, including a root array or an empty array. Scalars and null variants are leaves. Siblings share the same depth. FerrumDB allows up to 64 arrays along any path to bound recursive stack use. This is a local encoder limit.
3. After validation, the writer appends headers and data in order. `write!` formats decimal numbers directly into the vector. `extend_from_slice` copies bulk bytes without decoding. Multiple calls append consecutive frames. Use `clear()` between independent outputs to retain capacity.

Validation adds a traversal but skips scanning bulk payloads. For a frame with N nodes, B encoded bytes, and depth D, encoding takes amortized O(N + B) time and O(D) auxiliary stack space. The destination needs B additional bytes and may grow. The encoder has no separate byte-size limit and requires the complete frame and output in memory.

## Planned responsibilities

| Component | Responsibility |
| --- | --- |
| Entry point | Wire together configuration and runtime components as they are introduced. |
| Server | Bind the TCP listener, manage connection lifecycles, own the synchronization boundary and perform per-connection network I/O. |
| Protocol | Decode and encode RESP2 frames. Test framing with raw byte sequences, including partial reads and multiple frames in one buffer. |
| Commands | Validate names, arity, and argument types. Execute Redis command semantics through the store API and produce transport-independent replies. |
| Storage | Own keys, typed values, and metadata. Enforce expiration at access time and support bounded background cleanup. Account for memory and apply the configured eviction policy. |
| Persistence | Record ordered mutations in an append-only file, save consistent snapshots, and restore state from snapshots and logs. Define when writes are acknowledged and how recovery handles a partial log tail. |
| Replication | Stream a consistent initial state to replicas and apply subsequent mutations in primary order. Define how a replica catches up after reconnecting. |
| Configuration | Parse and validate settings such as the listen address, memory limit, eviction policy, and persistence paths when those features are introduced. |

## Future ownership and concurrency

The current thread-per-connection design needs resource limits and a shutdown policy. A future asynchronous transport could retain the same private socket and decoder ownership. Release shared access before socket I/O. Synchronous AOF writes use the database execution boundary to preserve mutation order. Evaluate contention with measurements before changing the locking strategy.

## Proposed directory structure

```text
ferrumdb/
├── src/
│   ├── main.rs
│   ├── lib.rs
│   ├── runtime.rs
│   ├── config.rs
│   ├── server/
│   ├── protocol/
│   │   ├── mod.rs
│   │   ├── frame.rs
│   │   ├── decoder.rs
│   │   ├── incremental.rs
│   │   ├── error.rs
│   │   └── encoder.rs
│   ├── command.rs
│   ├── command/
│   │   ├── info.rs
│   │   ├── integers.rs
│   │   ├── strings.rs
│   │   ├── tests.rs
│   │   └── tests/
│   │       ├── batches.rs
│   │       ├── info.rs
│   │       ├── integers.rs
│   │       └── strings_and_size.rs
│   ├── storage.rs
│   ├── storage/
│   │   ├── stats.rs
│   │   ├── stats/
│   │   │   └── tests.rs
│   │   └── strings.rs
│   ├── persistence/
│   └── replication/
├── tests/
│   ├── command_properties.rs
│   ├── concurrency.rs
│   ├── redis_concurrency.py
│   ├── redis_interop.py
│   ├── resp2_decoder.rs
│   ├── resp2_incremental.rs
│   ├── resp2_encoder.rs
│   ├── resp2_properties.rs
│   ├── startup.rs
│   ├── storage.rs
│   ├── storage_operations.rs
│   ├── storage_properties.rs
│   ├── storage_stats.rs
│   ├── tcp_server.rs
│   ├── test_database_client.py
│   └── test_network_benchmark.py
├── examples/
│   ├── concurrent_clients.py
│   ├── database_client.py
│   ├── fragmented_array.rs
│   ├── network_benchmark.rs
│   ├── network_benchmark/
│   │   ├── tests.rs
│   │   └── workload.rs
│   ├── resp2_client.py
│   └── storage_stats.rs
├── benches/
│   ├── common/mod.rs
│   └── storage.rs
├── benchmarks/
│   ├── export.py
│   ├── network_report.py
│   ├── network_runner.py
│   ├── report.py
│   ├── results/network/
│   └── results/storage_baseline.csv
├── docs/
│   ├── benchmarks.md
│   ├── compatibility.md
│   ├── concurrency.md
│   ├── network-benchmarks.md
│   └── architecture.md
├── .gitignore
├── Cargo.lock
├── Cargo.toml
└── README.md
```

The current `server.rs` has one optional submodule, `server/metrics.rs`. Add other modules as their features arrive. Keep focused unit tests near their implementations and use `tests/` for checks that exercise the executable or multiple components.
