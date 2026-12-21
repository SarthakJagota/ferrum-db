# FerrumDB execution engines

Phase 6D keeps **mutex** as the default. **Dedicated** is an experimental way to serialize the same 16 commands. Both engines run entirely in memory and lose all state on process exit. Neither is production ready.

**Recommendation C — keep dedicated experimental.** All 30 primary throughput medians favored mutex. Dedicated gave much more even progress and shorter extreme stalls at high concurrency. The costs were lower throughput, higher typical latency and more coordination. See the [full comparison and charts](../benchmarks/results/engine_comparison/report.md) and the [decision](#decision).

## Run one engine at a time

```sh
cargo run --release
cargo run --release -- --engine mutex
cargo run --release -- --engine dedicated
cargo run --release -- --port 0 --engine dedicated --queue-capacity 1
cargo run --release -- --version
```

The listener binds to `127.0.0.1:6380` unless given another port. Zero requests a free port. Read the actual address from the banner. The default dedicated capacity is 1,024 messages. The CLI rejects duplicate flags, unknown engines, missing values and capacities outside 1–65,536. The upper bound prevents an accidental enormous channel allocation. The option applies only to dedicated execution. Library callers can keep using `server::serve` or pass an explicit `Engine` to `serve_with_engine`.

## Where serialization happens

A socket worker owns its `TcpStream`, incremental RESP2 decoder, 4 KiB input buffer, growable output vector and the unread suffix of the current read. A complete frame owns its binary keys and values. The private [Worker enum](../src/server.rs) routes execution and protocol failures. This keeps the decoder, encoder, dispatcher and store independent of the engine choice. No trait object or request channel is needed for mutex execution.

```mermaid
sequenceDiagram
    participant A as TCP worker A
    participant S as Mutex over ServerState
    participant B as TCP worker B
    A->>S: Lock, execute one command, count outcome
    S-->>A: Owned Frame, release guard
    B->>S: Lock, execute one command, count outcome
    A->>A: Encode and write
    S-->>B: Owned Frame, release guard
```

With the default engine, the accept loop and workers hold `Arc` handles to one mutex. `Arc` shares lifetime. A `MutexGuard` grants exclusive access to the state for the duration of a scope. A response owns its bytes, so it can outlive the guard. A poisoned mutex fails closed. There is no attempt to use a partially mutated store.

```mermaid
sequenceDiagram
    participant L as Listener
    participant W as TCP worker
    participant Q as Bounded inbox
    participant D as Sole database thread
    participant R as Private reply slot
    L->>Q: Accepted(port)
    L->>W: Move socket and session into worker
    Q->>D: Record acceptance
    W->>W: Decode a complete frame
    W->>Q: Execute(frame, reply sender)
    Q->>D: Move request to owner
    D->>D: Execute and count completion
    D->>R: try_send(owned response)
    R-->>W: Receive reply
    W->>W: Encode, write, advance pipeline
```

In [dedicated mode](../src/server/dedicated.rs), one named thread constructs and exclusively owns `ServerState { store, runtime }`. The only shared items are communication handles and a lifetime marker. A worker moves the frame and a clone of its reply sender into the inbox. Moving a `Vec<u8>` transfers the allocation without copying its payload. Command handlers can still copy data when constructing owned replies such as GET. Both paths call the same `ServerState::execute`. The owner never accesses client sockets.

### Ordering, errors and INFO

- The mutex acquisition order or the owner's receive order determines what each command sees. No clock orders requests sent on different sockets. A successful acknowledgement precedes a later request sent because of that acknowledgement.
- The engine finishes one command before the next. This includes checking NX or XX, read-modify-write arithmetic, overflow validation, the 16 MiB string policy, multi-key validation and storage accounting. MGET sees a single snapshot. MSET cannot expose half an update. A pipeline preserves per-connection response order but other clients can execute between its commands.
- The listener submits `Accepted` before launching that worker. Even if execution of this event is delayed, that worker cannot overtake it. An accepted socket counts even if its worker fails to start. An unrecoverable framing or truncation error submits one `ProtocolError` before the terminal error reply. Connection-local command errors leave the stream usable.
- Only `Execute` counts as a command. INFO reads the already completed outcomes, storage counters, port and uptime, then counts its own outcome. All counters keep the existing saturating arithmetic. Internal events never enter the public command namespace.

### Backpressure and memory

`sync_channel(capacity)` parks a producer when no slot is free. That worker stops consuming socket input. When kernel buffers fill, TCP flow control reaches the sender. A busy queue can also delay the listener's acceptance accounting. A larger inbox can absorb bursts but also lets more requests wait behind a slow command. It cannot increase the service rate of a single owner.

A worker submits at most one request, including in a pipeline. For 64 workers, 128 and 1,024 slots both exceed the maximum simultaneous command count. Connection and protocol events share this inbox. The bound is on **messages**. Even considering only one 16 MiB value per queued SET, 1,024 such values would occupy 16 GiB if enough workers were active. Blocked producers, stored values, keys, multi-argument frames, pending replies, worker stacks and socket buffers add to memory use. Channel slots do not reserve maximum-size strings. An unbounded inbox would allow the backlog to grow with the number of producers. This experiment does not cap the connection count or total memory.

### Replies, disconnections and shutdown

Each session creates one reusable `sync_channel(1)`. Exclusive `&mut self` access and a receive before the next submission enforce the single outstanding request. The owner uses `try_send` so a full slot or dropped receiver cannot park the database thread. A full slot would indicate a violated invariant. In either failure case the undeliverable response is dropped. A socket close can instead happen after successful delivery to the worker. The database has already recorded the command in either case. There is no automatic replay, rollback or exactly-once guarantee across client reconnects.

A subtle failure case arises because a worker keeps its own reply sender. If the owner panics, blocking forever in `recv()` would still appear legal to the channel. The owner holds the only strong reference to an empty lifetime marker. The session checks a weak reference on a one-second receive timeout. It keeps waiting while the owner exists. The timeout neither cancels a slow command nor retries it. Dropping the inbox wakes blocked submitters. Engine errors close the affected worker and report that restart is required. An idle listener can remain blocked in accept until the next connection exposes the failure. No empty replacement database starts.

The owner creation error propagates. If client thread creation fails, the unstarted closure drops its socket and session. A finite server joins remaining workers, submits `Shutdown` and joins the database handle. A fatal listener error also sends shutdown and joins the owner without waiting on idle socket reads. Pending work after shutdown can fail. Dropping all command senders also ends the receive loop after queued work drains. The benchmark harness waits for client completion and reaps each private server process. Process termination is distinct from the internal join exercised by finite-server tests. Production signal handling, graceful draining on fatal errors and admission control remain outside this phase.

## Reproduce and interpret the comparison

```sh
cargo test --lib server::dedicated
cargo test --test tcp_server --test concurrency
cargo build --release
# Use the existing optional redis-py environment for the next two commands
python -B tests/redis_interop.py
python -B tests/redis_concurrency.py
python -B tests/test_engine_comparison.py
python -B benchmarks/engine_runner.py --output target/comparison-smoke
python -B benchmarks/engine_report.py target/comparison-smoke
python -B benchmarks/engine_runner.py --mode full --output target/comparison-full
python -B benchmarks/engine_report.py target/comparison-full
```

Choose a new output directory each time. The standard-library [runner](../benchmarks/engine_runner.py) builds locked release binaries, copies them to a temporary directory and uses private ephemeral loopback ports. The [report generator](../benchmarks/engine_report.py) can regenerate summaries and SVGs from environment, run and worker files. Earlier [network](network-benchmarks.md) and [tail](tail-latency.md) datasets remain separate.

| Experiment | Design | Runs |
| --- | --- | ---: |
| Primary | Six workloads × 1, 8, 16, 32 and 64 clients × two engines × three repetitions | 180 |
| Pipeline | Eight clients, GET and shared INCR, three additional depths × two engines × three repetitions | 36 |
| Fixed arrivals | Eight clients, GET at 25k, 50k and 100k offered/s × two engines × three repetitions | 18 |
| Queue | Dedicated GET and shared INCR, 32 and 64 clients × five capacities × three repetitions | 60 |

- Each matched pair uses the same uninstrumented server binary. The first engine alternates between repetitions and across configurations. With three repetitions one order necessarily occurs twice. Separate diagnostic runs rotate capacities. TCP_NODELAY is on for clients and off for servers. The client and server compete for the same host.
- Each worker warms up for 200 commands before a common scheduled start. Increment counters reset after warmup and are checked after the run. GET, SET and mixed operations use 10,000 keys with deterministic 64-byte binary values and seed 314159. The mixed plan shuffles nine reads and one write per complete ten-command group. A repeated 65,536-entry plan and partial final groups allow small deviations. The server starts empty for each case.
- Primary 64-client windows last five seconds. All other full windows last three. The deadline stops new dispatches. Throughput includes final drain time. Each sample runs from dispatch through validation of the last reply in a batch. Timed depth-one samples are individual commands. At depth 4, 16 and 64 latency describes the entire pipeline. All replies are validated. Wrong replies, timeouts and failed counter checks stop the run.
- Closed-loop clients cannot issue more work during a stall. The fixed-arrival mode gives each worker an absolute round-robin schedule. A busy worker skips superseded slots and can only send one request at a time. It yields while waiting for a future slot. Missed slots have no latency sample. Delay runs from scheduled arrival to dispatch. Scheduled latency includes that delay. The generator shares CPU with the server and cannot model an unlimited open loop.
- Percentiles pool samples within each run. Tables use the median of three run statistics. The observed range describes variability. It is not a confidence interval. Peak and worst gap denote the largest observation across repetitions. For worker completions x, Jain's index is `sum(x)^2 / (n * sum(x^2))`. One means equal counts. The longest completion gap includes launch delay, idle time at the end and any final drain. Fair counts can still hide short stalls.
- Relative throughput change is `100 × (dedicated − mutex) / mutex`. Latency reduction reverses that numerator. Undefined ratios are blank in CSV. CPU uses Windows process kernel plus user seconds divided by wall seconds across the entire client invocation, including preparation, warmup, measurement and reporting. This avoids depending on mid-run sampler wakeups. It also means CPU intervals are wider than latency windows. On other systems the comparison leaves these fields blank.

### Diagnostic timing boundaries

The optional `lock-metrics` feature adds monotonic `Instant` timestamps. Workers accumulate bounded local summaries and log after use. The runner matches worker ports and excludes control traffic and warmup. Dedicated abandonment records cover failed channel deliveries, excluding later socket errors. No additional hot global lock or INFO field is introduced.

| Measurement | Interval |
| --- | --- |
| Mutex wait | Attempt to successful guard acquisition, including scheduling |
| Mutex hold | Acquired guard through command completion just before release |
| Submission | First enqueue attempt through return of the successful send, including blocking on a full queue |
| Observable residence | Positive time from send return until execution begins |
| Execution | Owner starts dispatch through completed outcome and owned response |
| Delivery | End of execution until the worker receives the response |
| Engine round trip | Worker starts enqueue until it receives the response |
| Client latency | Dispatch through validated reply, including both socket paths and scheduling |

The standard channel exposes no exact enqueue timestamp. The owner may dequeue before the sender resumes. In that case observable residence is zero and submission can overlap execution or delivery. Treat residence as a lower bound and avoid adding the stages. A saturation event is a first `try_send` that finds the inbox full, followed by a blocking send of the same unsent message. Diagnostic overhead and differences in timing boundaries preclude treating mutex wait and queue residence as equivalent.

## Decision

The [294 runs](../benchmarks/results/engine_comparison/runs.csv) completed **100,975,156 commands with zero failures**. They used Windows 11 on an i5-12450H with 12 logical processors, Rust 1.100.1 and Python 3.14.3. The primary matrix alone accounted for 63,256,104 replies. The [worker data](../benchmarks/results/engine_comparison/workers.csv) cover 7,668 worker runs.

| GET at 64 clients | Mutex | Dedicated |
| --- | ---: | ---: |
| Median commands/s | 144,962 | 99,932 |
| Throughput range | 131,654–149,040 | 93,038–101,845 |
| p50 | 102.0 µs | 616.1 µs |
| p99 | 441.6 µs | 1,187.5 µs |
| p99.9 | 121.165 ms | 1.727 ms |
| p99.99 | 280.161 ms | 3.468 ms |
| p99.99 range | 30.985–288.953 ms | 1.254–5.534 ms |
| Worst latency in all three runs | 763.702 ms | 7.426 ms |
| Median Jain index | 0.91514 | 0.99967 |
| Median longest worker gap | 801.451 ms | 4.160 ms |
| Server / client cores | 4.96 / 5.01 | 4.95 / 3.53 |

**Which latency matters?** Dedicated cut GET p99.99 by 98.8% at 64 clients. It also raised p99 by 168.9% and reduced throughput by 31.1%. The third mutex run changed shape substantially, with a 9.302 ms p99 and a 30.985 ms p99.99. Its worst delays were less extreme than in the first two runs. Across all six 64-client workloads, 11,462 of 12,769,064 mutex requests took over 100 ms. None of 8,527,314 dedicated requests did. The 1 ms threshold tells a different story, with 273,719 mutex and 316,634 dedicated requests exceeding it. These observations establish no upper latency guarantee.

**Where the cost appears.** At one client GET already lost 25.6% throughput, consistent with paying for a request handoff and wakeup on an uncontended path. At 64 clients GET used roughly the same server core count for less completed work. The median server CPU cost across the entire invocation per measured GET was 39.9 µs for mutex and 55.2 µs for dedicated. This estimate includes setup. It cannot isolate channel costs or prove a scheduling cause. At eight clients and pipeline depth 64, GET reached 234,593 versus 144,438 commands/s. The dedicated worker still waits for each response. At 100,000 offered GET/s, dedicated missed 103,916 of 900,000 arrival slots, compared with 14,136 on mutex. The missed arrivals make the lower offered-load latency samples incomplete evidence of capacity.

**Queue size changes where work waits.** With 64 GET clients and one slot, median submission took 771.596 µs and observable residence averaged 12.794 µs. At 1,024 slots those figures were 0.179 µs and 566.011 µs, with execution averaging 1.702 µs. A shorter residence alone can indicate that workers waited outside the queue. At 32 clients, GET throughput reached 103,075/s at 128 slots and 98,926/s at 1,024. At 64 clients the corresponding medians were 96,355/s and 98,155/s. Both sizes avoided measured saturation. The sweep recorded 4,646,601 full submissions and zero abandoned replies. There is no defensible single optimum here.

**Why retain the experiment?** Both paths pass the same command and concurrency contracts. The owner gives future persistence a natural place to order mutations and future expiration a single place to coordinate state changes. Long commands, synchronous log writes or large expiration batches could delay everything behind them. Head-of-line blocking is possible on both engines. This small-value experiment did not isolate a deliberately slow command or measure memory high-water marks. Dedicated adds a queue, reply lifecycle, a thread and failure paths. Mutex remains simpler and faster in sustained throughput. Keep the experiment available for a later review of workloads that value extreme tails over throughput. A repeat on separate client and server cores or hosts with longer windows would help separate scheduling effects from database work.
