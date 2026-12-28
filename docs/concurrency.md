# How FerrumDB serves concurrent clients

## AOF ordering across engines

SAVE and FERRUMDB.COMPACT hold the mutex guard or dedicated owner until their file operations finish. The live-state iterator borrows the store, so serialization requires neither a clone of the dataset nor concurrent mutation support. Foreground commands and maintenance wait during the operation. Socket writes still happen outside the execution boundary. After publishing a compaction, the owner switches to the locked replacement handle and removes the same due keys it excluded from the image before admitting another operation. [Compaction execution and publication](persistence.md#journal-replacement-and-writer-locks)

When AOF is enabled, the mutex guard or dedicated owner retains exclusive access through effect collection, append and any required sync. Network encoding and writes happen afterward. An AOF failure prevents further execution before another command can inspect tentative state. Active expiration uses the same journal order as commands. Graceful shutdown stops maintenance and drains admitted work. The mutex coordinator joins its maintainer before the final sync, and the dedicated owner runs the final sync before its thread exits. Disk stalls delay commands and can outlast a socket grace period. [Write ordering and durability](persistence.md#execution-and-visibility)

## Command time and lazy cleanup

The [expiration clock](expiration.md) belongs to the store. Keyed operations sample it only when deadlines exist. The mutex worker has already acquired the guard and the dedicated owner has already dequeued the request. Queue and lock wait time therefore count toward expiration. One sample covers all keys, conditions, length checks and dependent changes in that command. Separate commands in a pipeline can cross a deadline.

A GET can free an expired entry. Both engines already provide exclusive access, so this requires no extra lock. MGET reclaims due records before borrowing survivors. The returned frame owns its bytes before another command can mutate the map. DBSIZE and INFO report physical counts without performing maintenance themselves. Key expiration does not affect socket timeouts, drain deadlines or worker shutdown.

## Active expiration and shutdown

The mutex engine starts one worker when the expiration interval is nonzero. It waits on the lifecycle condition variable without the database lock. At a tick it reads an atomic hint recording whether the previous command left any deadlines. A false hint lets it skip the database lock for that tick. A concurrent insert may wait until the next tick. With pending deadlines the worker takes the existing mutex for one batch and releases it before waiting. Command execution and cleanup share that lock, and neither performs socket I/O under it.

The dedicated owner uses the time remaining until the next tick as its inbox receive timeout. It also checks the schedule after each message, so continuous traffic cannot suppress maintenance. A maintenance batch does not use a queue slot, and ready requests keep their inbox order. Each engine starts the next interval when the maintenance attempt ends. Missed ticks never trigger catch-up batches.

Shutdown wakes the mutex worker through the lifecycle condition variable. An in-flight batch can finish. The dedicated owner stops scheduling batches while draining, keeps consuming accepted commands, and exits when it receives the shutdown marker after workers join. The listener joins the maintenance worker or owner before reporting shutdown complete. For a finite stream source, admitted clients can finish naturally before maintenance is stopped. [Schedule and limits](expiration.md#active-expiration)

With `everysec`, the existing maintenance path also tracks an independent monotonic sync deadline. Both engines use the earlier deadline when waiting. The mutex worker acquires the database guard for its sync, and the dedicated owner syncs between inbox messages even during sustained traffic. A clean tick performs no file I/O. Sync work needs no inbox slot or worker reply. On failure the owner marks persistence terminal and signals shutdown. During drain, the final sync follows all admitted command execution. [Sync timing and counters](persistence.md#synchronization-and-acknowledgement)

## Expiration under concurrent traffic

The Phase 7E TCP test uses four simultaneous workers with each engine and a capacity-one dedicated inbox. It checks that MGET never observes a partially applied MSET, APPEND keeps a live deadline, and PERSIST and deadline replacement can race while unrelated due keys are reclaimed. GET accepts either the live value or missing according to when it runs. The test also races reads against sequential DEL and recreation, with the missing interval visible between the two commands.

The observer waits for expiration counters and verifies the physical count before any worker accesses the unvisited fixtures. It then checks concurrent INCR starting from an expired key and a single SET NX winner. The lifecycle suite also covers shutdown with a due backlog and active expiration disabled. Assertions use command results and bounded waits, without prescribing the order of independent clients.

## Connection management

[Phase 6E](server-lifecycle.md) limits live workers to 128 by default. Only the listener owns the worker registry. RAII permits and a short lifecycle mutex protect admission and consistent client snapshots independently of the database. Both engines observe the same shutdown boundary.

## Engine selection

Both engines use the same TCP workers. The default mutex design is detailed below. With `--engine dedicated`, the listener records admission locally before spawning the worker. Each worker submits a decoded frame and waits for its private reply before it submits another. Replies to frames from the same read are sent together. The database thread alone updates storage, command and protocol counters. Its nonblocking reply send leaves it free to handle another client even when a TCP reader stalls.

Queue capacity limits pending messages. A full queue parks producers, while the listener remains independent of the inbox. Commands serialize in dequeue order and other clients may run between pipeline entries. [Execution engines](execution-engines.md) covers bounded submission, owner exit and the [matched results](../benchmarks/results/engine_comparison/report.md).

## Default mutex design

Phase 6A lets multiple TCP connections make progress independently. The database still executes **one command at a time**. This separates a network question, “Which sockets have bytes ready?”, from a consistency question, “Which command can observe or change the database now?”

## Why an idle client used to block everyone

In Phase 5E, `main` bound a loopback `TcpListener` and passed `listener.incoming()` to [`serve`](../src/server.rs). That function created a local `Store` and `Runtime`. It borrowed both mutably into a direct call to `handle_connection`, then waited for that function to return before requesting the next stream.

Suppose A sent PING and received PONG. The handler would block reading A's next request. B could complete the TCP handshake and sit in the operating system's accept queue. Even a complete PING from B could get no reply until A disconnected. A stalled write had the same effect. The [idle client regression](../tests/concurrency.rs) keeps A connected, requires B to receive PONG before its deadline, then asks A to PING again.

## One owner for each socket, several owners for one database

```mermaid
sequenceDiagram
    participant L as Listener
    participant A as Worker A
    participant S as Shared server state
    participant B as Worker B
    L->>A: Move socket A and clone Arc
    A->>A: Wait for a complete frame
    L->>B: Move socket B and clone Arc
    B->>S: Lock and execute SET
    S-->>B: Owned OK, release guard
    B->>B: Encode and write OK
    A->>S: Lock and execute GET
    S-->>A: Owned bytes, release guard
    A->>A: Encode and write bytes
```

| Lifetime | Owner | Contents |
| --- | --- | --- |
| Server | Accept loop and workers via `Arc` | One `Store` with its storage statistics, one `Runtime` with start time, port and counters |
| Accept loop | `serve` | Incoming stream iterator and handles for workers awaiting cleanup |
| Connection | One worker | `TcpStream`, 4 KiB input array, incremental decoder, partial requests, reusable output vector |
| Command | Worker holding a guard | Complete input frame, temporary borrows of the store and runtime, then an owned reply |

```rust
struct ServerState {
    store: Store,
    runtime: Runtime,
}

type SharedState = Arc<Mutex<ServerState>>;
```

- `Arc::clone(&shared)` makes another strong reference to the same allocation. Only the atomic ownership count changes. There is no database copy. The listener can return to accepting while the worker lives independently. The inner state drops when the last strong owner goes away.
- `Rc` updates its reference count without cross-thread synchronization. Rust prevents passing it to a new thread. `Send` means ownership can safely move between threads. `Sync` means a shared reference can safely cross a thread boundary. The compiler checks these requirements on what the `move` closure captures.
- `Arc` alone gives each owner shared access. Two owners cannot both obtain `&mut Store` from shared references. A `Mutex` grants one guard at a time. The guard permits mutable access and releases the lock when it drops. This is resource management through Rust's `Drop` mechanism.
- One guard covers both the data and the counters. There is no second lock to acquire in the wrong order. The command layer takes ordinary borrows and never reacquires the mutex. Storage and RESP2 remain usable without a network server.

## A request from wire to wire

1. The worker reads into its own array. The decoder consumes the new slice and retains any incomplete frame. Neither step touches the mutex.
2. For a complete frame, the worker checks the drain flag and, if still running, obtains the guard. The dispatcher validates the request, runs the entire command and builds an owned `Frame`. The runtime records success or command error exactly once.
3. The block ends and the guard drops. The worker clears its output vector, encodes the frame, drops the frame and writes the bytes under one deadline. Only then does it process the next frame in the same input slice.

This abridged example combines the mutex path of [`Worker::execute`](../src/server.rs) with the caller's reply step.

```rust
let response = {
    let mut state = lock_state(shared)?;
    state.execute(request)
};
reply(stream, &mut output, response, config.write_timeout)?;
```

A GET hit copies bytes while the stored value is protected. A packet carrying the old value can still be in flight while another client replaces the key. An owned response makes that safe. MGET performs both its budget calculation and copying under the guard. INFO builds its text payload there as part of the command. The separate RESP2 encoder runs after unlock. Large copies and report formatting still contribute to lock time.

The listener records the stream's port under the lifecycle mutex. A worker takes a separate brief guard to record a terminal protocol error. That temporary guard drops at the end of the counter statement, before the error reply. No guard spans a socket call, thread creation, join, logging, sleep or disk access. If a reader stops draining a socket, its worker retries nonblocking writes until the response deadline without preventing other commands from taking the lock.

## Why lock the whole command?

Imagine two clients incrementing a counter initially equal to 7. Protecting each map lookup and each write separately still allows this schedule.

| Step | Worker A | Worker B | Stored value |
| --- | --- | --- | --- |
| 1 | Reads 7 | | 7 |
| 2 | | Reads 7 | 7 |
| 3 | Writes 8 and replies 8 | | 8 |
| 4 | | Writes 8 and replies 8 | 8 |

One increment vanished. With one guard from the lookup through checked arithmetic, replacement and accounting, the next worker reads 8 and writes 9. Either worker can go first. The two results are 8 and 9.

| Commands | What remains indivisible |
| --- | --- |
| INCR, DECR, INCRBY, DECRBY | Parse, read, check signed overflow, update and return the new integer |
| SET with or without NX or XX | Test membership and apply or reject the write |
| APPEND | Validate the projected length against 16 MiB, extend the value and report its length |
| MSET, MGET | Apply the full batch or take one consistent multi-key view |
| GET, STRLEN, EXISTS, DBSIZE, DEL | Finish all lookups or removals, including duplicate-key handling, before the next command |
| PING, ECHO, INFO and command errors | Build the response and record its outcome, including the snapshot rule for INFO |

**Ordering is per connection.** A worker handles frames in order. It releases the guard for every reply, so another worker can run between a pipelined SET and GET. If B overwrites the key between A's commands, A can see B's value. TCP accept order gives no command ordering across clients. To establish a dependency, wait for the writer's acknowledgement before issuing the dependent read. There is no transaction, fairness guarantee, rollback or retry protection.

## Statistics and failures

The lifecycle state counts accepted streams before spawning, including an accepted socket whose worker fails to start. The dispatcher borrows `&mut self.store` and `&self.runtime` from disjoint fields. Once dispatch returns, the runtime borrow ends and `completed` records the result. INFO therefore observes all preceding command completions and excludes its own. A later INFO includes that first INFO. Storage counters, memory, peak bytes and keyspace belong to the same snapshot. Counters keep their [existing saturating rules](architecture.md#when-counters-advance). No separate atomic counters are needed.

| Event | Action |
| --- | --- |
| Clean EOF | End this worker. Drop its socket, buffers, decoder and strong reference. |
| Truncated EOF or malformed frame | Count one protocol error and attempt one error reply. Discard the remaining input and close this client. |
| Valid command returning an error | Count a command error, send the reply and continue with that connection. |
| Read or write error | Retry interrupted reads. A terminal I/O error ends that worker. A completed mutation and its statistics survive a failed reply. Blindly retrying INCR could increment twice. |
| Worker creation fails | `thread::Builder::spawn` returns an error. Dropping the unstarted closure releases its stream and reference. Log the failure and keep accepting. |
| Listener fails | Skip interrupted, aborted and reset accepts. Other listener errors propagate to the entry point. |

### Poisoning policy

If a thread unwinds while holding the mutex, an invariant might be broken. On poison, `lock_state` returns an I/O error that requires a restart. It never extracts the inner state or clears the poison flag. Workers end on their next failed acquisition. The live accept loop detects poisoning and initiates a drain before returning the error. A finite input also checks for poison after its remaining workers finish. The unit test deliberately panics in a child holding the guard and verifies that subsequent access fails closed. Restarting loses this in-memory database.

## Worker lifetime and limits

The listener spawns one OS thread per admitted connection. Every live loop iteration reaps completed handles using `is_finished` and `join`. Dropping a join handle would detach a live thread. A weak socket reference permits read interruption while the worker owns the socket. The bounded registry is scanned in time proportional to its current size.

During shutdown the listener stops admitting work, releases the listening socket, interrupts reads and allows the current response to drain. After the grace window it shuts down both directions of remaining sockets, joins workers, then joins the dedicated owner if present. The compatibility iterator waits for clients to finish naturally on input exhaustion. See [shutdown semantics](server-lifecycle.md#shutdown-policy).

Worker stacks and socket buffers remain outside storage accounting. Idle expiry is optional. Large commands can delay other commands, and many maximum-sized values can still exhaust memory.

## Measuring contention

The [Phase 6C diagnostics](tail-latency.md) add optional bounded event records to the lock summaries. They use connection-local sequence numbers to match measured requests after warmup. A worker's elapsed acquisition time includes scheduling delays. The default build retains the same mutex and socket policy.

The [network benchmark](network-benchmarks.md) compares the ordinary release build with an optional `--features lock-metrics` build. Only complete commands are timed. Each worker timestamps the lock request, successful acquisition and point just before releasing the guard. It updates two local histograms after unlocking. It emits one summary on exit. There is no global metrics lock or INFO extension.

Wait includes acquisition and any scheduling delay. Hold includes command validation, response construction and counter updates. Socket I/O, RESP2 encoding, connection bookkeeping and terminal protocol errors are outside these samples. A sum of waits from several blocked threads can exceed the wall-clock interval. Compare per-acquisition figures and the paired throughput runs before drawing conclusions.

## Reproduce the checks

```sh
cargo test --test concurrency -- --nocapture
cargo test --test concurrency -- --test-threads=1 --nocapture
cargo test --lib server::tests::poisoned_state_refuses_further_access
cargo test --lib server::dedicated
cargo test --test tcp_server
```

The TCP and concurrency helpers run each scenario on both engines, using a one-message inbox for the dedicated tests. The test harness binds ephemeral loopback ports, uses bounded channels and socket deadlines, and waits for explicit replies. Serialized test execution runs one test at a time. Workers inside that test still run concurrently. The slow-reader test pauses after the header of a 16 MiB payload, lets a second connection change the key and verifies the original payload. The test makes no assumption about the kernel's send buffer capacity.

For an interactive run, see the [standard-library demonstration](../README.md#try-the-server) and [optional redis-py checks](../README.md#independent-client-verification). These workloads test correctness. The [storage benchmark](benchmarks.md) measures a different path.
