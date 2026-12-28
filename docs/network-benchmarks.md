# FerrumDB network benchmarks

> The [Phase 10A comparison](performance.md) has the newest results. The pipeline figures below predate grouped replies. The duration client now also accepts pipelined SET, and `--ttl-ms` gives every written key a lifetime.

## Phase 6D matched comparison

The [engine comparison](execution-engines.md) uses fresh release binaries on private loopback ports. [Results, CSVs and charts](../benchmarks/results/engine_comparison/report.md) are independent of the earlier datasets. The duration client now supports SET and the 90/10 mix at depth one and whole-batch GET and shared INCR at greater depths. Fixed arrivals remain depth-one GET. Every full run uses the same seed-derived key prefix because the comparison runner starts a new server for every case.

```sh
python -B benchmarks/engine_runner.py --output target/engine-smoke
python -B benchmarks/engine_report.py target/engine-smoke
python -B benchmarks/engine_runner.py --mode full --output target/engine-full
python -B benchmarks/engine_report.py target/engine-full
```

Choose unused output paths. The runner alternates which engine goes first and reserves `lock-metrics` for a separate dedicated queue sweep. The report validates the matrix, per-worker counts, percentile ordering, observed timing bounds and arrival totals before writing derived files. In the raw runs CSV, `completed` counts commands and `batches` counts latency samples. Nanosecond columns in the summary hold medians, with `_low` and `_high` for the observed range. Relative changes in `comparisons.csv` use the matched mutex medians as denominators.

## Earlier measurements

The [Phase 6C investigation](tail-latency.md) adds fixed-duration and bounded fixed-arrival modes. Its raw data and charts live in a separate directory. The fixed-operation measurements below are the original Phase 6B baseline.

Phase 6B measures the existing thread-per-connection server over real TCP. No synchronization strategy changed. The [measurement tables and nine charts](../benchmarks/results/network/report.md) link to individual configurations. The [raw rows](../benchmarks/results/network/raw.csv), [pilot runs](../benchmarks/results/network/calibration.csv), [summaries](../benchmarks/results/network/summary.csv) and [environment](../benchmarks/results/network/environment.json) are separate. The earlier [storage measurements](benchmarks.md) remain a different experiment.

## Reproduce on an otherwise idle machine

From the repository root, use the following commands in PowerShell or Git Bash. They require Cargo and Python 3.10 or newer. The runner builds the client and both servers in release mode using the locked dependencies. The Rust load generator uses FerrumDB's protocol module and the standard library. The Python tools use the standard library.

```sh
python -B benchmarks/network_runner.py --output target/network-smoke
python -B benchmarks/network_report.py target/network-smoke
python -B benchmarks/network_runner.py --mode full --reps 3 --seconds 1.25 --seed 314159 --output target/network-full
python -B benchmarks/network_report.py target/network-full
python -B benchmarks/network_runner.py --mode confirm --output target/network-confirm
python -B benchmarks/network_report.py target/network-confirm
cargo test --example network_benchmark
cargo test --all-features
python -B tests/test_network_benchmark.py -v
```

Ordinary Cargo tests include the example's correctness checks. They do not start a benchmark. Pick a new output directory for each run. The runner refuses to overwrite an existing directory. It flushes each completed row to disk. A failed client, missing worker, invalid response or timeout stops the run with an error. The reporter rejects incomplete matrices. Regenerate just the derived charts, summary and tables from the recorded CSV with `python -B benchmarks/network_report.py benchmarks/results/network`. Smoke mode skips calibration and charts. It uses four workers, 80 commands each and depth four. It checks all ten workloads plus traced GET and shared INCR.

### One custom workload

The runner is the preferred entry point. For manual use, build with `cargo build --release --bin ferrumdb --example network_benchmark`. Start `target/release/ferrumdb --port 0` in its own terminal. Set PORT below to the port printed by that **disposable** server. Windows adds `.exe` to the binary paths.

```sh
target/release/examples/network_benchmark --host 127.0.0.1 --port PORT --clients 8 --operations 20000 --workload read-heavy --keys 10000 --size 64 --depth 1 --warmup 200 --seed 314159
```

The client accepts a numeric IP address. Its defaults are 127.0.0.1, port 6380, one client, 50,000 PINGs, 10,000 keys, 64-byte values, depth one, 500 warmup commands and seed 314159. It uses a time-derived key prefix and leaves its data in that process. Stop the disposable server after use. Avoid running it against a database you use for anything else.

The client accepts 1–256 workers and pipeline depths, up to 100,000 keys, 1–65,536 bytes per value and up to four million planned commands including warmup across workers. The key × value budget is 32 MiB. The depth × width × (value size + 96) budget is 256 KiB. These guards bound preparation, sample memory and batch traffic. They are client policies. The runner further limits value data to 8 MiB. The server retains the existing 16 MiB stored-string limit and has no total memory cap.

## What happens in a run

```mermaid
sequenceDiagram
    participant R as Python runner
    participant C as Rust coordinator
    participant W as Load workers
    participant S as Private server
    R->>S: Start release binary on loopback port 0
    R->>C: Pass the announced port and configuration
    C->>S: Populate data over a control connection
    C->>W: Share prepared immutable request templates
    W->>S: Connect, warm up and validate
    W->>C: Signal ready and wait
    C->>S: Reset counters if applicable
    C->>W: Start clock and release all workers
    W->>S: Write a batch and read ordered replies
    W->>C: Return finish instants and latency samples
    C->>S: Verify final counters
    C->>R: Emit CSV
    R->>R: Check results and optional worker summaries
    R->>S: Terminate and reap this child
```

- [The runner](../benchmarks/network_runner.py) copies the two builds and load generator into a temporary directory. It starts a fresh server **per pilot and per repetition**, checks its two startup lines and processes only its own child. There is no shared database or FLUSH command. Readiness has a ten-second timeout. Each load process has a 90-second timeout. Cleanup uses terminate, wait, and kill on timeout.
- [The generator](../examples/network_benchmark.rs) uses one connection per worker plus a control connection. Each worker has its own output vector, buffered socket, incremental RESP2 decoder, operation plan and sample vector. Connect, read and write timeouts are ten seconds. Scoped threads borrow the immutable request templates. Channels let the coordinator wait for all workers before releasing them. Preparation, connection establishment, warmup, counter resets and final checks are outside the timed workload.
- The control connection populates every data slot using SET or MSET and validates each acknowledgement. Counters warm up on the measured keys, then reset to zero while all workers are waiting. The client checks each INCR reply advances on its connection, with consecutive integers for independent keys. It verifies the shared final value or **every** independent final value. A clean half-close checks for extra replies.
- [Workload generation](../examples/network_benchmark/workload.rs) uses SplitMix64 with separate deterministic streams for each worker and warmup. Random draws select slots with replacement by modulo. Byte values derive from seed and key index. Each SET writes the same deterministic bytes for that key. This permits exact concurrent GET validation without imposing an artificial cross-client order. It exercises overwrites of fixed-length data. It does not test fresh insertion rate or changing value lengths.
- Mixed plans shuffle groups of ten choices. Every full group has the exact target split. A partial last group can change the ratio in a custom run. The CSV records actual planned read and write command counts, including one write per INCR. PING contributes neither. The seed reproduces the plan and values. The key prefix, randomized hash layout and OS schedule can differ.

## Experiment matrix

| Workload | Requests | What the comparison tests |
| --- | --- | --- |
| `ping` | PING only | Transport, dispatch and accounting without key access |
| `get`, `set` | 100% GET or SET | Present reads and existing-key overwrites |
| `read-heavy`, `balanced`, `write-heavy` | GET/SET ratios 90/10, 50/50, 10/90 | Mixed reads and writes across the same keyspace |
| `shared`, `independent` | INCR on one key or one key per worker | Key locality under the same global mutex |
| `mget`, `mset` | Four keys per command | Fixed groups of four contiguous keys selected at random. Report commands/s and four times as many key operations/s |

The full design uses **103 plain configurations and 14 matching traced configurations**. Each has three repetitions. The core uses depth one at 1, 2, 4, 8, 16, 32 and 64 clients. All applicable values are 64 bytes across 10,000 keys. GET and shared INCR include tracing at all seven levels. The runner alternates plain-first and traced-first order for each pair.

- Payload runs use GET and SET at 1, 8 and 32 clients. Sizes of 16, 64 and 256 bytes use 10,000 keys. Sizes of 1, 4, 16 and 64 KiB use 8,192, 2,048, 512 and 128 keys respectively. The 64-byte rows reuse the core runs. The shrinking keyspace changes cache locality alongside payload size.
- Pipeline runs use eight clients and depths 1, 4, 16 and 64 for GET, SET and shared INCR. Depth one reuses the core. MGET and MSET use eight clients and depth one.
- Each plain pilot runs at least one group per client, with a target of up to 12,000 commands or roughly 32 million payload bytes in total. The runner chooses the group size as the least common multiple of ten and the depth. Pilot throughput times 1.25 seconds, divided by clients and rounded to groups, sets the per-worker command budget for all repetitions including traced runs. Warmup uses the larger of twice the pipeline depth and the minimum of 200, floor(1 MiB / value size) and floor(1,600 / clients). The target is a calibration goal. Timing is by fixed command count, so actual durations vary.

## Interpreting the metrics

**Throughput.** The coordinator reads `Instant` just before releasing workers. The end is the latest recorded worker completion, before that worker's socket shutdown and before joining, sorting or verifying final counters. Throughput is total successful commands divided by this one elapsed interval. It includes gate release skew, batch assembly and client CPU work. MiB/s counts successful application value bytes only, excluding keys, framing, numeric replies, ACKs and kernel overhead.

**Latency.** A worker times from just before writing a prepared batch until it has decoded and checked its final reply. At depth one this measures one command. For deeper pipelines the sample covers the **entire batch**, with no division by depth. A worker waits for all replies before sending another batch. Comparisons use corresponding expected frames, including binary data and MGET position. Reordering identical replies such as two OKs is unobservable. Pipelines remain non-transactional.

**Aggregation.** No samples are discarded. Each worker stores a nanosecond integer per batch. A run concatenates and sorts all workers' samples, then reports min, arithmetic mean, nearest-rank median, p95, p99 and max. For percentile p use the one-based element at ceil(p × N / 100). A run with no samples due to failure has zero placeholders and is rejected. Clock resolution can be coarser than a nanosecond. Aggregating runs takes the median of each run-level statistic. Chart whiskers span the minimum and maximum of the repetitions. They do not estimate confidence intervals. Raw data preserves extrema, elapsed times, actual command budgets and all error counts.

**Errors.** Completed equals validated successes plus incorrect or error replies. An interrupted exchange records remaining operations as unfinished, separate from completed failures. The client prints the measured row before final counter validation. Consumers must check its exit status. Connection and setup errors abort before a valid row. The runner refuses to include failed results as successful performance data.

**Closed loop and coordinated omission.** Waiting for replies reduces offered demand precisely when service slows. A fixed arrival stream could queue additional requests during a pause. Those requests are absent here, so the measured tail can understate latency under sustained independent arrivals. A client and server sharing a machine also compete for CPU time, scheduler slots, memory bandwidth and cache.

## Optional lock instrumentation

The [feature-gated code](../src/server/metrics.rs) takes three `Instant` readings around the existing command guard in [server.rs](../src/server.rs). Wait spans request through successful acquisition. Hold spans acquisition through the instant just before guard drop. Only complete command dispatches are included. Connection accounting, protocol errors, socket waits, encoding and writes are excluded. The protected region still includes command validation, database operations, owned frame construction, INFO payload generation and runtime updates. The poisoning policy is unchanged.

Each connection updates local sums, maxima and two 32-bin histograms after unlocking. At exit it emits a single stderr record. The runner sets `FERRUMDB_LOCK_SKIP` to the warmup command count and matches records by the temporary client port, excluding the control connection. It checks that every measured worker contributed exactly the expected command count. Port numbers are discarded before saving results.

Lock percentile estimates combine bin populations across all workers. The first bin covers zero through one nanosecond. Subsequent inclusive upper bounds are 2, 4, 8 and so on through 2³⁰ ns. The overflow bin uses the observed maximum as an upper bound. Exact means use total nanoseconds divided by acquisitions. Timing calls affect the hold time, scheduling can inflate either interval, and histogram work can delay the next request. Simultaneous waits overlap. Never divide accumulated waits by wall time to estimate a percentage of execution blocked.

## Measured results on this host

Windows 11 build 26300, Intel Core i5-12450H, 12 logical processors, 4,896 MiB available at startup. Rust 1.100.1, Cargo 1.100.1 and Python 3.14.3. The release sweep began at 2026-12-21 17:49:08 UTC with seed 314159. HEAD was `210bc18091195202abdf5341129ead5eabc6a6ac` with local Phase 6B changes. This identifies the base revision. Rebuilding the benchmark also requires these source changes. The Rust client explicitly enables TCP_NODELAY. The loopback server retains its default disabled setting. No CPU affinity, scheduler policy, power state or background workload was controlled.

### Scaling and mixed traffic

All rates below are median successful **commands per second** across three plain runs. The mix columns give GET percentage, with SET making up the remainder. The last column reports the median of three GET p99 values.

| Clients | PING | GET | SET | 90% | 50% | 10% | Shared INCR | Independent INCR | GET p99 µs |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 37,150 | 37,262 | 36,132 | 36,582 | 34,646 | 35,283 | 37,875 | 37,121 | 54.6 |
| 2 | 55,506 | 66,272 | 64,425 | 67,760 | 66,867 | 68,063 | 69,079 | 69,738 | 55.7 |
| 4 | 82,797 | 83,813 | 81,178 | 88,273 | 84,359 | 78,083 | 84,085 | 84,238 | 84.5 |
| 8 | 120,143 | 132,294 | 133,844 | 126,050 | 115,804 | 118,351 | 127,069 | 126,530 | 94.6 |
| 16 | 159,729 | 157,979 | 145,213 | 137,433 | 115,450 | 98,328 | 133,081 | 102,041 | 204.9 |
| 32 | 149,826 | 146,181 | 139,597 | 152,151 | 148,786 | 91,043 | 144,165 | 144,366 | 304.2 |
| 64 | 163,430 | 161,259 | 165,344 | 164,936 | 165,213 | 163,054 | 164,112 | 164,028 | 318.7 |

![Median commands per second across the concurrency sweep](../benchmarks/results/network/scaling.svg)

At depth one, GET rose from 37,262 commands/s at one client to 157,979 at 16. It fell to 146,181 at 32 and recovered to 161,259 at 64. Four times the connections from 16 to 64 gained only 2.1% in GET throughput while p99 rose from 204.9 to 318.7 µs. PING followed a similar shape. The evidence suggests diminishing returns around 16 clients for these workloads, with no universal saturation point. SET reached the highest core median of 165,344 at 64 clients. The fastest individual core run was 168,718 commands/s for 90% reads at 32 clients.

At 32 clients the write-heavy median was 91,043 commands/s and individual runs spanned 74,618–132,648. At 64 clients all three mixed medians fell between 163,054 and 165,213. The measurements do not establish a stable cost ranking by read percentage. Shared and independent counters reached 164,112 and 164,028 commands/s at 64 clients. Independent keys offered no consistent advantage under the same lock. This experiment does not predict how sharded counters would behave.

### Contention and measurement cost

![Mean time to acquire the command mutex](../benchmarks/results/network/wait.svg)

GET's median run mean wait rose from 42 ns at one client to 181 ns at eight, 1.67 µs at 16, 43.17 µs at 32 and 78.10 µs at 64. The median mean hold at 64 clients was only 0.666 µs. Shared INCR reached 117.17 µs mean wait and 0.679 µs mean hold at 64. Short holds and long waits can coexist when many threads compete, or when the OS deschedules a worker during an acquisition.

The distribution matters more than the mean here. In each 64-client traced GET run, the p99 wait bin ended at 4.096 µs, while maximum acquisition times ranged from 417 to 528 ms. Maximum holds in those same runs were 58–237 µs. The three **plain** GET runs had maximum batch latencies of 582, 500 and 321 ms. The worst plain shared INCR reached 625 ms. The two builds are separate observations. We cannot pair an individual client stall to a particular lock event. These outliers warrant investigation even though typical lock waits are short.

Across the 14 matched settings, the signed change in median commands/s with tracing ranged from −8.4% to +2.4%. At one client GET changed by −2.2%, at 16 by −0.3%, and at 64 by +1.1%. At 64 clients shared INCR changed by −0.8%. Small positive differences and wide ranges show that three repetitions cannot resolve a fixed instrumentation penalty. The traced run that reached only 78,636 GET/s at 16 clients remains in the results. See the [lock comparison and maximum delays](../benchmarks/results/network/report.md#command-mutex).

### Payloads, pipelines and batches

At eight clients, moving from 64 B to 64 KiB reduced GET from 132,294 to 51,061 commands/s and SET from 133,844 to 59,766. GET mean latency grew from 56.00 to 145.27 µs and p99 from 94.6 to 267.7 µs. For SET the mean rose from 56.17 to 119.91 µs and p99 from 98.7 to 202.9 µs. Large reads and writes transferred 3,191 and 3,735 MiB/s of logical values respectively on loopback. Those figures exclude protocol overhead and do not describe a physical link. More allocation, copying and kernel work are plausible explanations. This design does not isolate them.

Eight clients, depth-one versus batched runs. Entries show median **commands/s** and **p99 batch µs** for the original three runs.

| Depth | GET/s | GET p99 | SET/s | SET p99 | Shared INCR/s | INCR p99 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 132,294 | 94.6 | 133,844 | 98.7 | 127,069 | 97.1 |
| 4 | 203,042 | 216.8 | 217,502 | 222.6 | 201,015 | 227.6 |
| 16 | 207,236 | 832.5 | 254,872 | 705.8 | 269,214 | 704.4 |
| 64 | 267,138 | 2,616.0 | 246,376 | 2,575.2 | 152,324 | 5,346.6 |

Depth four improved throughput for all three. Deeper pipelines increased batch completion times. The depth-64 GET median was 2.02 times the depth-one rate. This sensitivity to batching suggests per-exchange overhead matters. The generator still assembles buffers, drives blocking sockets, decodes, validates and times every batch. It can limit throughput. These tests cannot assign the gains solely to fewer client writes, scheduling, protocol work or server execution.

At depth one and eight clients, four-key MGET reached 118,309 commands/s (473,238 keys/s) while MSET reached 112,041 commands/s (448,164 keys/s). They used 10,000 keys in 2,500 groups, with p99s of 109.1 and 115.6 µs respectively.

### Calibration quality and follow-up

All 103 pilots and 351 measured runs completed. The 309 default-server repetitions finished 41,063,880 commands. The 42 traced repetitions finished 5,442,840 commands and the same number of measured acquisitions. There were zero failed or unfinished commands. The main matrix had 303 runs within one to three seconds and 48 shorter ones. Median measured duration was 1.217 s, with a range of 0.150 to 2.667 s. None were discarded.

The original peak of 281,725 commands/s was a **150 ms shared INCR run** at depth 16. That configuration ranged from 58,038 to 281,725 commands/s. Treating the best short sample as sustained capacity would be particularly misleading. In contrast, depth-64 GET delivered 266,159–270,484 commands/s across the original three runs. See the [per-run data](../benchmarks/results/network/raw.csv).

The [follow-up](../benchmarks/results/network/confirm/report.md) uses eight clients and **five** repetitions per depth on fresh plain servers. It fixes operations per worker at 24,000, 32,000, 40,000 and 40,000 respectively to avoid the short pilot problem. All 20 runs lasted 1.25–2.05 seconds rounded to two decimals. All 5,440,000 INCR commands succeeded. The original results remain separate.

| Depth | Median INCR/s | Lowest–highest | p99 batch µs |
| ---: | ---: | ---: | ---: |
| 1 | 130,283 | 117,607–133,117 | 103.6 |
| 4 | 163,761 | 144,037–187,844 | 256.7 |
| 16 | 197,560 | 156,258–246,739 | 751.1 |
| 64 | 199,864 | 158,871–256,011 | 2,986.8 |

The longer runs support a benefit from batching. They do not establish a winner between depths 16 and 64. At depth 64, median throughput increased only 1.2% over depth 16 while p99 batch time grew nearly fourfold. For this workload, depth 16 is the more useful starting point if the application can batch requests.

## What the measurements can separate

| Potential cost | Evidence in this harness | Further investigation needed |
| --- | --- | --- |
| Acquisition and critical section | The optional build times these intervals directly. The ordinary build measures the end-to-end effect of the entire path. | Scheduling, timer cost, contention and OS lock handoff can all affect wait time. A blocked thread and a runnable but unscheduled thread can look alike here. |
| Thread creation and scheduling | Each connection gets a thread before the gate opens. The scaling sweep increases runnable client and server threads together. | A connection-churn benchmark would measure creation. CPU scheduling traces or separate load hosts would distinguish preemption from lock contention. |
| Socket I/O and framing | PING exercises reads, incremental RESP2 decoding, dispatch, accounting, encoding, a blocking reply write and the client's corresponding work. Depth sweeps change socket call patterns. | PING is a reference workload. Subtracting its time from GET would not isolate storage. Count syscalls and sample CPU stacks before attributing time to networking, parsing or encoding. |
| Allocation, hashing and copying | The server decodes owned input, hashes keys, moves SET buffers into storage, copies GET hits into owned replies and copies again when encoding. The client also decodes and compares bytes. Payload and multi-key runs vary this combined work. | Allocation counts, copy costs, CPU cache misses and kernel buffering need independent measurements. The older single-threaded storage results exclude this path. |
| Statistics | Every command records a runtime outcome inside the mutex. Writes also update storage and capacity statistics. | This phase does not disable accounting, time its fields separately or change the consistency contract. |

## Architecture choices for a later experiment

| Design | Concurrency and possible benefit | Complexity, memory, fairness and deadlock risk | Multi-key operations and INFO | Future expiration and persistence |
| --- | --- | --- | --- | --- |
| A. Current mutex | One reader or writer at a time. Short commands pay one acquisition. Keeps the measured baseline. | Lowest complexity and one lock. Slow holders and unfair reacquisition can delay others. No cross-lock ordering. | One guard gives atomic batches and one coherent snapshot. | Expiration checks fit under the guard. Capture mutation order there and move blocking persistence work outside it. |
| B. RwLock on storage | Concurrent readers, exclusive writers. Helps only if useful read work overlaps and shared counter traffic remains cheap. | Moderate cost. Extra synchronization for statistics. OS-dependent reader or writer starvation and lock-order or upgrade hazards. | One read guard spans MGET and one write guard spans MSET. INFO needs a coordinated snapshot of storage and runtime. | Lazy expiry can turn a read into a write, requiring a recheck. Define a writer order for logging. |
| C. Sharded maps | Different shards can read and write concurrently. A single hot key still serializes. | High complexity. More maps, locks and spare capacity. Acquire distinct shards in stable order to avoid cycles. Hot shards can be unfair. | Lock all relevant shards through both passes or the entire write. INFO needs a snapshot barrier or a consistent versioning protocol. | Per-shard expiry is natural. Durable multi-key order and recovery require coordination. |
| D. Single execution thread | Concurrent I/O with serialized commands. May reduce lock handoffs and improve locality, with queue and reply overhead. | Moderate to high complexity. Bound queue memory and define fair service. Slow commands cause head-of-line blocking. Avoid circular waits on full queues or dropped clients. | Submit each whole command and build INFO on the owner. Never block the owner on a socket. | Schedule expiration on the owner. One ordered mutation stream simplifies log sequencing. |
| E. Async networking | Fewer OS threads for idle connections. With a mutex, command execution stays serial. | High migration cost. Task buffers remain. Long CPU work can starve an executor. Never keep a synchronous guard across a suspension or wait cycle. | Preserve the current command boundary and INFO ordering, or delegate to an owner. | Schedule timers independently. Serialize expiry and mutation logging with the database owner. |

A read lock alone cannot preserve this server's behavior. A successful GET still updates shared runtime counts. A separate contended mutex on those counts can recreate serialization. Independently sampled atomic counters also let INFO observe a mixture of outcomes unless the snapshot boundary is redesigned. Any proposed change must pass the existing counter, failed-write, poisoning and multi-key tests before its throughput can be compared.

## Recommendation

Keep the current mutex for the next measurement. The strongest reason to investigate it is the rare half-second stalls at 64 clients. Short median holds and the similar PING and GET rate curves make a general claim of lock saturation premature. Reducing ordinary map lookup time alone may do little for the slowest requests.

For the next experiment, run a fixed-duration GET and shared INCR comparison at 8, 16, 32 and 64 clients, at least five repetitions in randomized order. Record p99.9, p99.99, per-worker completions and the timestamps of exceptional waits and holds. Collect OS scheduling traces on matched runs. Check whether a waiter was runnable but unscheduled, blocked behind repeated acquisitions by other workers, or waiting for one long holder. Measure the client and server separately on assigned cores or separate hosts, keeping the same protocol, keyspace and offered load. Add a fixed-arrival experiment to see how much tail latency the closed loop hides.

If long acquisition gaps persist with runnable workers, compare the current server with a single execution owner and a bounded queue under identical workloads. If batching and transport dominate and worker wait stays low, investigate socket write patterns and client saturation first. A read lock or sharding would need evidence that parallel storage work can repay the extra synchronization and snapshot complexity. These are proposed experiments only. No alternative backend or scheduling policy was implemented.
