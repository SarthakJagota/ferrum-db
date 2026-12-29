# FerrumDB tail latency and worker fairness

**Phase 6C · diagnostic results.** The ordinary server still uses one OS thread per socket and one mutex for the store and runtime. The sharpest change in this experiment came between 8 and 16 clients. At 64 clients the typical GET was still fast, but roughly one in 913 took over 100,000 µs. Delayed mutex acquisition explains a substantial subset. Client workers also lost time before sending anything.

[All workloads and nine charts](../benchmarks/results/tail_latency/report.md) · [Run distributions](../benchmarks/results/tail_latency/runs.csv) · [Per-worker data](../benchmarks/results/tail_latency/workers.csv) · [Server data](../benchmarks/results/tail_latency/locks.csv) · [Matched requests](../benchmarks/results/tail_latency/events.csv) · [Environment](../benchmarks/results/tail_latency/environment.json)

## Measurements

The main matrix completed 111 release runs, 37 configurations with three repetitions each. There were **44,363,090 validated replies and zero command failures**. Dropped arrival slots are a separate outcome. No primary scenario was skipped. This is local Windows 11 build 26300 on a Core i5-12450H, 12 logical processors, 4,390 MiB available at startup, Rust and Cargo 1.100.1, Python 3.14.3. The run began 2026-12-21 at 18:12:55 UTC against HEAD `b005f0d` with local Phase 6C changes. The client and server shared the machine. No processor pinning, background-load isolation, security or OS scheduling changes were applied.

**Directly measured.** The table uses uninstrumented GET on 10,000 populated 64-byte values, one outstanding command per connection and seed 314159. Each repetition ran for three seconds, or six seconds for the 64-client GET controls. Counts sum the three repetitions. Rates, ranks and Jain indices are medians of the three run statistics. Worst is the largest sample across those runs. All latency columns are in **µs**.

| Clients | Replies | GET/s | p99 | p99.9 | p99.99 | Worst | Jain |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 292,416 | 34,435 | 102.0 | 160.6 | 391.3 | 5,424.9 | 1.00000 |
| 4 | 722,571 | 80,664 | 82.3 | 114.2 | 276.0 | 2,242.4 | 0.99983 |
| 8 | 1,112,936 | 121,104 | 104.2 | 140.0 | 374.2 | 10,622.4 | 0.99206 |
| 12 | 1,387,863 | 152,036 | 187.2 | 986.0 | 4,907.0 | 29,720.6 | 0.94298 |
| 16 | 1,396,796 | 154,813 | 256.1 | 5,514.1 | 25,450.8 | 75,258.3 | 0.88432 |
| 32 | 1,405,305 | 155,112 | 472.1 | 33,099.2 | 65,614.3 | 275,736.3 | 0.96365 |
| 64 | 2,737,837 | 151,862 | 561.8 | 107,736.5 | 200,848.1 | 1,265,230.6 | 0.90454 |

Eight of the 111 runs had fewer than 100,000 samples, including at least one single-client GET repetition. The p99.99 estimates in those groups are especially sensitive to individual pauses. See the minimum run size in the linked report.

![Extreme latency by client count](../benchmarks/results/tail_latency/p9999.svg)

**Directly measured.** Plain GET exceeded 10,000 µs once in 1,112,936 replies at eight clients, 32 times in 1,387,863 at 12, 845 times in 1,396,796 at 16, and 4,308 times in 1,405,305 at 32. Using one event per 10,000 replies as a descriptive marker, 16 was the first tested count above it. Stalls above 100,000 µs first appeared at 32 clients. Median throughput changed little between 12 and 64 while p99.9 rose from 986 to 107,736.5 µs.

### How many requests were slow?

All 2,737,837 plain 64-client GET replies. Counts overlap because each threshold is strict and cumulative.

| Longer than (µs) | Count | Share |
| ---: | ---: | ---: |
| 100 | 1,155,036 | 42.18790% |
| 500 | 29,190 | 1.06617% |
| 1,000 | 19,581 | 0.71520% |
| 5,000 | 11,469 | 0.41891% |
| 10,000 | 9,669 | 0.35316% |
| 50,000 | 5,942 | 0.21703% |
| 100,000 | 2,998 | 0.10950% |
| 250,000 | 252 | 0.00920% |
| 500,000 | 10 | 0.00037% |

### Fairness and launch delays

**Directly measured.** At 64 clients, the medians of run-level minimum, median and maximum worker rates were 1,122, 2,082 and 3,822 commands/s. The median max/min ratio was 3.35 and the median coefficient of variation was 0.325. At 16 clients Jain's index fell to 0.88432, then improved to 0.96365 at 32 despite worse latency. One 64-client worker had a 1,265,805.3 µs interval without a completion. The largest start-to-first-dispatch offset was 995,105.9 µs. That interval precedes the first measured socket request and is absent from its request latency.

**Supported inference.** Progress is uneven. Similar cumulative counts cannot rule out a temporary stall. No connection is identified across private server lifetimes. The results cannot show that a specific thread or client is consistently disadvantaged between runs.

### Traced GET and individual outliers

The [lock summary](../benchmarks/results/tail_latency/lock_summary.csv) pools histogram bins within each run. Below, mean times weight each acquisition equally across all three runs. Counts include events regardless of detailed retention.

| Clients | Acquisitions | Mean wait µs | Mean hold µs | Max wait µs | Max hold µs | Wait >10,000 µs | Affected worker-runs |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | 1,093,000 | 0.311 | 0.916 | 805.6 | 318.5 | 0 | 0/24 |
| 32 | 1,397,644 | 37.716 | 0.805 | 270,310.1 | 577.9 | 1,392 | 96/96 |
| 64 | 2,704,158 | 131.246 | 0.827 | 725,010.7 | 800.7 | 4,431 | 192/192 |

**Directly measured.** At 64 clients, counts above 10,000 µs per worker ranged from 2 to 50 with a median of 22. Even waits above 100,000 µs affected 180 of 192 worker-runs. There were 18,312 eligible events and 17,858 retained at 64 clients. All 4,431 waits above 10,000 µs were retained, verified against exact per-worker counters. At 8 and 32 clients all eligible events were retained. The [histograms](../benchmarks/results/tail_latency/histograms.csv) contain all waits.

The examples below join one client and server observation by run, worker and post-warmup sequence. All durations are µs.

| Run | Worker | Sequence | End to end | Wait | Hold | Residual |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 25 | 29 | 12,380 | 270,411.8 | 270,310.1 | 0.8 | 100.9 |
| 31 | 11 | 1,279 | 835,170.9 | 725,010.7 | 1.9 | 110,158.3 |
| 31 | 61 | 5,304 | 479,944.0 | 219,570.8 | 2.1 | 260,371.1 |
| 67 | 56 | 9,179 | 462,061.1 | 461,772.6 | 0.9 | 287.6 |
| 106 | 30 | 12,421 | 522,082.5 | 480,205.6 | 1.5 | 41,875.4 |

**Directly measured.** Of 2,671 traced 64-client GET responses above 100,000 µs, 1,115 also waited over 100,000 µs to acquire the mutex. For 817 responses, measured acquisition covered at least 90% of the corresponding request. At 32 clients the same counts were 44, 17 and 15. Matched intervals establish where time elapsed. They cannot distinguish OS descheduling from a mutex blocked by other workers.

**Supported inference.** The acquisition path is the clearest directly timed server contributor to some stalls. No measured critical section in the traced GET workers lasted even 1,000 µs. A single expensive holder cannot explain waits lasting several hundred thousand µs. Repeated handoffs, a succession of short holders, a paused waiter or time outside dispatch remain possible. The data do not support blaming the global mutex alone for the overall tail.

### Socket and instrumentation controls

All three arms use the same depth, seed, warmup, keyspace and time window per client count. Each variant runs first, second and third once across the repetitions. Plain means no timing and the original server socket setting. Changes below are ratios of median commands/s to the plain server. Latency columns give median p99.99 in µs.

| Clients | Tracing rate change | Both TCP_NODELAY rate change | Plain | Trace | Both TCP_NODELAY |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | −1.48% | +0.50% | 374.2 | 1,387.2 | 2,360.6 |
| 32 | −0.27% | −0.71% | 65,614.3 | 58,338.1 | 58,463.7 |
| 64 | −1.41% | −0.06% | 200,848.1 | 206,809.9 | 199,646.0 |

**Supported inference.** Neither control reliably removed the tail. Tracing cost a small amount of median throughput at each setting, and the extreme ranks moved in both directions. At eight clients a few pauses strongly affected the extreme rank. TCP_NODELAY on the server changed median throughput by less than 1% in each comparison. Three repetitions, alternating order and an uncontrolled shared host cannot establish equivalence or isolate Nagle buffering from delayed acknowledgements and other timing effects.

### Bounded fixed arrivals

**Directly measured.** Eight GET workers, three seconds, three repetitions per rate. Rates and p99 times are run medians. Counts pool all runs. Outstanding counts sum the three deadline snapshots, with at most eight per run and zero after draining. [Timestamp examples](../benchmarks/results/tail_latency/arrivals.csv) and [full distributions](../benchmarks/results/tail_latency/runs.csv) retain scheduled and actual timing separately.

| Offered/s | Achieved/s | Completed | Dropped slots | At deadline | Dispatch lag p99 µs | Sent to reply p99 µs | Scheduled to reply p99 µs |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 25,000 | 24,957 | 224,347 | 653 | 3 | 9.2 | 93.3 | 98.4 |
| 50,000 | 49,877 | 447,780 | 2,220 | 8 | 15.3 | 97.9 | 107.3 |
| 100,000 | 99,468 | 877,216 | 22,784 | 15 | 51.7 | 105.5 | 136.5 |

**Supported inference.** The scheduled-to-reply distribution shows delays invisible to dispatch-to-reply timing. At 100,000/s the runner missed 2.53% of slots across runs, including 20,350 in a single run. That is why the median achieved rate appears closer to the offer than the aggregate loss suggests. Arrival control became generator-limited in some windows. Dropped slots are not server errors. The result demonstrates an omission mechanism, without quantifying how long a real unbounded server queue would have become.

### CPU and scheduling

**Directly measured.** The main runner's interior sampler was itself delayed. Only 37 of 111 CPU sample pairs passed the conservative quality screen described below. The chart data retain all latency observations. Do not read an unusable CPU interval as an idle server. The [separate Windows follow-up](../benchmarks/results/tail_latency/cpu/cpu.csv) captured cumulative process CPU across one whole GET invocation per client count. It uses the same default release binary, parameters and 3 or 6 second workload window, including validation. The CPU denominator spans client launch through exit, including setup, warmup, waiting, sampling and reporting. These seven additional runs are excluded from the primary latency matrix.

| Clients | Server / client threads¹ | Server core equivalents² | Client core equivalents² |
| ---: | ---: | ---: | ---: |
| 1 | 6 / 6 | 0.49 | 0.48 |
| 4 | 9 / 9 | 2.22 | 2.00 |
| 8 | 13 / 13 | 3.85 | 3.71 |
| 12 | 16 / 17 | 4.96 | 4.81 |
| 16 | 21 / 21 | 4.49 | 4.43 |
| 32 | 37 / 37 | 5.25 | 4.86 |
| 64 | 69 / 69 | 5.34 | 5.29 |

¹ Median thread snapshots from the original plain GET runs. Snapshot timing can miss live workers. ² CPU seconds per elapsed second in the separate follow-up. These are process totals, not counts of runnable threads.

**Supported inference.** At 64 clients the two processes together averaged 10.63 logical cores' worth of CPU time on a 12-logical-processor machine. Competition with the load generator is credible. Even PING had a p99.99 of 200,726.8 µs. Shared and independent INCR reached 185,374.0 and 194,352.1 µs respectively. There is little support here for a problem specific to hot-key arithmetic.

**Unconfirmed hypotheses.** OS scheduling, lock handoff unfairness, preemption and socket wakeup delays could contribute. Process totals and timestamps cannot say whether an individual thread was runnable, asleep or blocked at a particular instant. This investigation did not establish a context-switch count or prove starvation. The experiments share one machine and sample only three repetitions per setting. No result establishes production capacity.

## One proposed Phase 6D experiment

**Test option E, a single database execution thread with bounded message passing, against the unchanged mutex server.** This would change how workers obtain service while retaining one command order and a coherent INFO snapshot. It directly tests whether the long, uneven acquisition path can be replaced by more predictable queue service. A queue can also amplify delays. The measurements justify an experiment, not a migration.

Keep the TCP workers, protocol, command set and accounting semantics constant. Give each connection at most one pending command. Limit outstanding work and keep the owner independent of socket writes and slow or disconnected recipients. Measure enqueue, queue residence and execution separately. Compare against the current server at 8, 16, 32 and 64 clients with shuffled order, longer repetitions and the same offered arrival rates. Judge the result by p99.9 and p99.99, requests above 100 ms, per-worker gaps, dropped arrivals, throughput and CPU. A faster median with more timed-out or unserved clients is not a win. Retain the original design if the tail or fairness gains are not reproducible.

| Option | Difficulty | Potential benefit | Correctness and interpretation risks |
| --- | --- | --- | --- |
| A. Keep the current mutex | Low | Small baseline, simple atomicity and snapshots | Existing long acquisition delays remain. No explicit fairness guarantee. |
| B. Move runtime counters out | Moderate | Could shorten the hold and let trivial commands bypass the store | Typical holds are already short. Separate updates can make INFO inconsistent or introduce another hot lock. |
| C. RwLock | Moderate | Parallel read access | Runtime writes still serialize progress. Read-to-write transitions, writer starvation and coherent snapshots need care. |
| D. Shard the map | High | Parallel commands on distinct shards | No help for one hot key. Ordered multi-lock acquisition, atomic MSET/MGET and INFO require a new protocol. |
| E. Dedicated owner | Moderate to high | Explicit service order, no database mutex handoff between socket workers | Queues introduce their own contention and copies. Head-of-line blocking, slow reply consumers and owner failure require isolation. |
| F. Bound connection workers | Moderate | Limit oversubscription and resource exhaustion | A connection owns a blocking read. Idle clients can use every slot. Rejecting clients can make apparent tail improvements misleading. |
| G. Change buffering | Low to moderate | Coalescing or reducing small-write delay could help some workloads | Depth-one evidence does not establish a durable gain. Batching changes latency and backpressure. |

This phase has no new execution model, admission policy, Redis command or dependency.

## How the experiment works

### Reproduction

From the repository root with Cargo and Python 3.10 or later, choose output directories that do not exist. The runner builds three release binaries, always starts a private server on an OS-assigned loopback port and reaps both processes on failure. It never connects to a pre-existing database. The baseline and historical CSVs stay separate. Use PowerShell or Git Bash.

```sh
python -B benchmarks/tail_runner.py --output target/tail-smoke
python -B benchmarks/tail_report.py target/tail-smoke
python -B benchmarks/tail_runner.py --mode full --threshold-us 100 --seed 314159 --output target/tail-full
python -B benchmarks/tail_report.py target/tail-full
python -B benchmarks/tail_runner.py --mode cpu --output target/tail-cpu
cargo test --example network_benchmark
cargo test --all-features
python -B tests/test_tail_latency.py -v
```

To rebuild only the derived tables and SVGs for this record, run `python -B benchmarks/tail_report.py benchmarks/results/tail_latency`. The supplemental CPU mode uses Windows process handles. Smoke mode checks nine configurations with 300 ms windows. It skips CPU sampling and charts.

The [client](../examples/network_benchmark/tail.rs) extends the existing release example with `--duration-ms` and optional `--rate`. Without these flags the [Phase 6B fixed-operation path](network-benchmarks.md) still runs. The [runner](../benchmarks/tail_runner.py) reuses the existing server lifecycle, build helpers and metadata. The [reporter](../benchmarks/tail_report.py) uses the existing chart palette and workload names. All measurements use the current thread-per-connection server and one shared database mutex.

### Earlier evidence and changes in methodology

The previous CSV contains 351 measured windows. Recomputing counts and rates from that file confirmed its 64-client depth-one GET medians of 161,259 commands/s, 76.9 µs p50 and 318.7 µs p99. The largest plain GET was 582,469 µs. In a separate traced build the median of the three mean waits was 78.098 µs and the median mean hold was 0.666 µs. The original data supported an investigation of lock acquisition. It could not associate the client maximum with a particular server acquisition.

- The earlier fixed command budget forced equal completed counts. A faster worker could finish early, changing the number of contenders for the rest of the run. A common deadline reveals differences in progress. The number of active workers may still fall near the end or lag at launch.
- Pilots, connection establishment, allocations for request templates, dataset preparation, warmup, resets and reporting are outside the measured window. Warmup is 200 validated commands per connection. Workers use independent deterministic 65,536-entry plans that wrap if exhausted. The seed reproduces the plans. TCP segmentation, OS scheduling, the key prefix and hash layout vary.
- The coordinator waits for readiness via bounded channels and sets one shared start 100 ms in the future. Workers sleep until that instant. Actual first dispatch can be late. It is recorded separately in `launch_ns`, affects throughput and the progress gap, and falls outside the first response latency. There is no per-request gate.
- Depth is always one. Each worker owns its socket, reads one full RESP2 reply and validates it before dispatching another command. Dispatch time is taken at the scheduling decision just before indexing and writing the prepared request. Completion follows validation. The interval includes client work, preemption, transport buffering, server processing and reply decoding. A worker can be delayed between replies as well.
- No new dispatch decision at or after the deadline is accepted. Each worker drains at most one outstanding reply. Throughput divides successful responses by the larger of the planned window and the latest response offset. The deadline count is the number of replies that completed past the window. Zero requests remain after a successful drain. Cleanup, process shutdown and quantile calculations are outside the wall interval. A fast worker's socket teardown can overlap a slower worker's drain.
- The counter reset is acknowledged after warmup. INCR checks per-stream progression, exact independent increments and the shared or individual final counts. GET checks the expected deterministic bytes of an existing key. Any error aborts the run. A fresh server isolates each setting and repetition.

### Tail latency and progress

A p99 of 200 µs means at least 99% of the measured replies completed within 200 µs. At a million observations, the slowest 10,000 lie beyond the p99 rank, compared with 1,000 beyond p99.9 and 100 beyond p99.99. A request in that last group can be orders of magnitude slower than the p99.

Each run merges all workers' individual durations, sorts once for the global distribution and selects the one-based rank ceil(N × p / 100). Ties stay in the population. Standard deviation is the population statistic. Min, mean, p50, p90, p95, p99, p99.9, p99.99, max and counts strictly above nine thresholds come from those observations. The report takes medians of **run** statistics at a given setting. It never averages worker percentiles. Rates above thresholds pool counts and denominators across runs. The reporter flags fewer than 100,000 samples for p99.99 and the rank becomes the maximum below 10,000 samples. Even above those counts, temporal dependence and only three repetitions limit precision.

Rust `Instant` is monotonic. Raw columns with the `_ns` suffix are nanoseconds. Tables use µs unless the unit is stated otherwise. Clock resolution is coarser than the stored units, so a very short wait can measure zero. In-memory samples contain three u64 offsets. Each worker is capped at floor(8,000,000 / clients) samples. Exceeding the cap fails the workload. Temporary binary samples are written only after the measured work, read by worker offset and sequence number, then discarded. Published results keep aggregate statistics, matched outliers and representative arrival records.

For each worker, throughput uses the same run denominator. The progress gap takes the maximum of launch to first completion, consecutive completion differences, and any final idle interval to the deadline. A late-draining completion is included. A worker with no completions has a full-window gap. A gap can include client-side delays before dispatch. It is not a mutex timer.

For completed counts x and n workers, Jain's index is (Σx)² / (n × Σx²). One means equal progress. A single worker making all progress gives 1/n. The coefficient of variation is population standard deviation divided by mean throughput. Undefined values for zero means, zero minima or empty populations are left blank. A high Jain score over six seconds can coexist with a long interruption followed by a burst. A long interruption is evidence of delayed progress. Establishing starvation would require knowing whether the worker was runnable, eligible and repeatedly denied service.

### Optional tracing and correlation

`lock-metrics` enables the [per-connection instrumentation](../src/server/metrics.rs). The runner additionally sets `FERRUMDB_TAIL_US` to 100. The default build includes neither timestamps nor event storage. The separate `bench-nodelay` build set the server socket's TCP_NODELAY flag. Since Phase 10B every build sets it, and that feature has no effect. These depth-one runs could not show the option's value, because it matters only when a pipeline needs more than one send. [Pipelined measurement](reliability.md#small-replies-waited-for-an-ack) The benchmark client always enables that flag. Each control changes only one server feature at a time.

The timer starts immediately before requesting the existing mutex and samples again immediately after the guard is obtained and just before release. After unlock the worker updates local statistics. Wait includes any preemption before or during acquisition. Hold includes command execution, owned reply construction and counters, including possible scheduling pauses. It excludes unlock cost, RESP2 encoding and socket I/O. Connection accounting and protocol errors never enter the command timing. INFO and poison rejection retain their original semantics.

- Each worker counts every wait strictly exceeding 100, 1,000, 5,000, 10,000, 50,000 and 100,000 µs. Histograms have inclusive powers-of-two upper edges in ns starting with 0–1, then 2, 4 and so on to 2³⁰. The last bin is overflow, bounded by the observed maximum for reporting. Histograms merge by summing bin populations. Means and maxima come from the original timings. Lock percentile columns are bucket upper bounds.
- A bounded worker-local heap retains the largest 128 events above the configured threshold, ordered by the larger of wait and hold. It records command labels from an allow list and never records keys or values. The worker flushes records at exit after releasing the database guard. No second database lock is acquired. Compare eligible and retained counts before interpreting event subsets.
- Connection identity uses the source port within one private server instance. The runner replaces that transient port with a worker number. The control connection is excluded. Sequence one is the first measured command after the 200 warmup commands on each stream. The client is depth one with no retries. The runner checks worker acquisition counts, unique sequence numbers and the matching client record. It rejects negative residuals.
- `server_start_ns` is relative to an origin in that server process. The client records offsets from the shared client start. These epochs are **never compared**. Only intervals on the same matched request are subtracted. Residual = client duration − measured wait − measured hold. It includes everything outside the two measured intervals, including both socket paths and scheduling. Durations summed across workers overlap and cannot be interpreted as a percentage of wall time.

### CPU and fixed arrivals

The [OS sampler](../benchmarks/process_sample.py) reads Windows process thread counts through Tool Help and kernel plus user CPU time with GetProcessTimes. CPU seconds divided by elapsed seconds give average core equivalents. Thread counts include sleeping, blocked, control and runtime threads. Neither metric identifies which threads were runnable. Sampling aims for an interior window starting about 300 ms after the scheduled start. The sampler can itself be delayed. CPU comparisons exclude missing, zero or overlong intervals and snapshots with fewer total threads than load workers. Raw fields remain visible for audit. Even a retained interval may include boundary work. No privileged scheduler trace, reliable context-switch series or per-thread CPU attribution was collected.

A closed-loop worker sends its next request only when the last one finishes. During a stall this suppresses demand, a form of coordinated omission. The bounded fixed-arrival prototype schedules GET slots at floor(slot × 10⁹ / offered rate) ns from the common start. Eight workers own interleaved slots. Each has one outstanding request and no backlog queue. Workers yield while early. When late, each sends the newest due slot and drops older unsent slots. A slot cannot be replayed. The deadline expires all remaining unsent slots. The accounting identity is offered = completed + dropped. A slow worker cannot transfer load to another lane.

Dispatch lag = sent − due. Scheduled latency = done − due. Both use exact timestamps for every delivered request. The output retains first, middle and last examples per connection and aggregate distributions. Dropped arrivals have no latency observation. The offered schedule is independent of service, but a worker's dispatch ability depends on its last reply and the OS. This bounded generator can understate the queueing of an unbounded open system. Drops must be read alongside percentiles.
