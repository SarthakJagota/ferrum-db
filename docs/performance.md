# Final performance optimization

Phase 10A measured the server as Phase 9 left it, chose two targets from those measurements, and compared both versions with identical workloads. Pipelined GET, SET and INCR now run about 1.6 to 3.8 times faster. Volatile and evicting writes gained less, or not measurably. Journaling 16 KiB values is about 1.7 times faster. Single commands per round trip did not change measurably.

[Before and after](../benchmarks/results/final_optimization/comparison/report.md) · [Noise floor](../benchmarks/results/final_optimization/baseline/report.md) · Reply wait experiment: [unbounded](../benchmarks/results/final_optimization/reply_wait/unbounded/report.md), [bounded](../benchmarks/results/final_optimization/reply_wait/bounded/report.md)

## Where the time went

One thread, no client, 64-byte values, on the unmodified code. These come from the first run of the timing harness.

| Stage | Time per operation | Assessment |
| --- | ---: | --- |
| Sending one reply | about 7,000 ns, plus 560 ns to switch socket mode twice | Dominant. Paid once per command, even inside a pipeline |
| CRC-32 of a journal frame | 177 ns at 64 B, 7,819 ns at 4 KiB, 127,822 ns at 64 KiB | Most of the frame encoding time. Runs under the database lock |
| Synchronizing a journal write | about 340,000 ns | This is the durability guarantee. Not a target |
| Handing a command to the dedicated engine | about 1,300 ns, against 80 ns for the mutex | Inherent in two thread switches |
| SET of a volatile key | 691 ns, against 290 ns persistent | Deadline index. Candidate tested and rejected |
| Evicting SET | 510 to 955 ns by policy | Small beside a send |
| Active cleanup | about 210 ns per key | Small and bounded by the batch size |
| Decoding a GET or SET | 213 or 274 ns | Small beside a send |
| Encoding a 64-byte reply | 35 ns | Negligible |
| Reading the wall clock | 25 ns | Negligible |

Phases 7 to 9 did not slow ordinary network traffic measurably. Eight-client GET reached 121,221 commands/s in Phase 6D and about 131,000 in the Phase 10A noise run. The runs used different windows on different days, so this only shows the absence of a large regression.

## Grouped pipeline replies

A client that pipelines sends several commands without waiting. The server used to make three system calls for every reply: switch to nonblocking mode, send, switch back. It now appends replies to one buffer and sends them together.

The buffer is sent when any of these is true:

- The received bytes are used up. This happens before every read, so a client never waits for a reply that is ready.
- 64 KiB is waiting. The buffer holds less than that plus one reply.
- The oldest reply has waited 250 µs when a command completes.

Commands that ran always get their replies, including when a protocol error, a shutdown or a failed journal ends the pipeline early. With `appendfsync always` each write is still synchronized before its reply enters the buffer. A command still executes under its own lock, and other clients can run between two commands of a pipeline.

One difference is visible if a client disconnects in the middle of a pipeline. The server may already have run more of the commands it received, because it no longer attempts a send after each one.

### Why the wait is limited

The first version had no time limit. It made pipelined SET with `appendfsync always` finish sooner on average, but its p99 grew from about 119 ms to between 209 and 275 ms in three 3-second runs. A worker used to pause for a send between commands, which let other clients take the lock. Without that pause it kept retaking the lock across slow disk writes. That explanation fits the result but was not traced directly.

With the 250 µs limit, p99 was 125 to 148 ms against 122 to 209 ms before, and the in-memory gains stayed. The final comparison shows 136 ms on both versions.

## Faster journal frames

The checksum read one byte per step. It now uses eight lookup tables and reads eight bytes per step, a technique known as slicing-by-8. The tables take 8 KiB and are computed at compile time. The frame buffer is also sized once instead of growing while the key and value are copied in.

The checksum values and file format are unchanged. A test compares the result with the bit-by-bit definition at every length up to 40 bytes and every alignment. Journals written by the old and new builds were each recovered by the other.

## Results

Medians of five matched repetitions with eight clients. Depth is the number of commands per batch, and latency covers the whole batch.

| Workload | Before /s | After /s | Ratio [range] |
| --- | ---: | ---: | ---: |
| GET, depth 1 | 117,638 | 119,581 | 1.02 [0.93, 1.58], not established |
| SET, depth 1 | 116,272 | 118,742 | 0.99 [0.98, 1.02], not established |
| GET, depth 4 | 204,880 | 406,028 | 2.01 [1.80, 3.05] |
| GET, depth 16 | 207,905 | 628,007 | 3.20 [2.95, 4.34] |
| GET, depth 64 | 176,483 | 521,697 | 2.96 [2.34, 4.54] |
| SET, depth 16 | 187,137 | 445,625 | 2.25 [1.73, 2.83] |
| Shared INCR, depth 16 | 164,317 | 636,057 | 3.75 [3.55, 6.24] |
| Dedicated GET, depth 16 | 107,426 | 183,597 | 1.77 [1.25, 1.86] |
| Dedicated SET, depth 16 | 95,025 | 159,394 | 1.57 [1.33, 3.82] |
| Volatile GET, depth 16 | 194,442 | 480,475 | 2.47 [2.23, 3.34] |
| Volatile SET, depth 16 | 169,208 | 199,140 | 1.07 [0.41, 2.25], not established |
| Journaled SET, 16 KiB values, `no` | 9,803 | 16,045 | 1.67 [1.57, 1.72] |
| Journaled SET, `always` | 1,484 | 1,402 | 1.06 [0.65, 1.16], not established |

"Not established" means the before and after runs overlap.

![Throughput ratio](../benchmarks/results/final_optimization/comparison/throughput_ratio.svg)

**The worst delays disappeared.** Before the change, 52 of 60 pipelined in-memory runs on the mutex engine had at least one batch slower than 250 ms, always between 303 and 318 ms at the maximum. After it, none of 60 did. The dedicated engine had none in either version. A delay that constant points to a network timer triggered by many small sends, but the cause was not traced.

![Latency ratios](../benchmarks/results/final_optimization/comparison/latency_ratio.svg)

## What was rejected

- **A flat deadline index.** Replacing the tree per deadline with one ordered set removed an allocation and simplified the code. Volatile SET took 969 to 1,032 ns against 894 to 933 ns in three alternating pairs, so it was dropped.
- **Merging the expiration lookup with the read.** Volatile GET cost about 22 ns more than persistent GET with the clock already being read. That is far below what these network runs can resolve.
- **Fewer clock reads.** A read costs 25 ns, and each command already reads the clock at most once.
- **One sync for several commands.** This could speed up `always` a lot, but it changes how writes are committed. Phase 10A kept the durability path as it was.

## Method

`final_runner.py` exports the "before" commit to a temporary folder and builds both versions in release mode. One load generator binary drives both, with the same seed, keys and options. The versions alternate within each repetition and swap which goes first. All scenarios finish one repetition before the next begins, so slow drift affects both versions. Every reply is checked.

```sh
python -B benchmarks/final_runner.py --before 629b01a --output target/final-new
python -B benchmarks/final_report.py target/final-new
python -B benchmarks/final_runner.py --before HEAD --smoke --output target/final-smoke
python -B tests/test_final_optimization.py
```

A full run takes about ten minutes and needs an otherwise idle machine. Choose a new output directory each time. `--after COMMIT` compares two commits, and naming the same commit twice measures noise. The recorded comparison ran on the uncommitted Phase 10A changes. Its environment file lists a hash of the sources and of each binary.

The runner originally omitted an undefined value from three CSV rows, in 32-client runs where one connection completed no command for a full second. The blank was restored in place, no measurement was changed, and the runner now writes fixed columns.

## Limits of these results

- This is one Windows 11 laptop with the client and server sharing its processor. Identical builds differed by up to about 2.4 times in single repetitions, although their medians stayed within about 12%.
- Runs last one second. For `always` that is about 1,400 commands, so its p99 rests on very few batches.
- With 32 mutex clients, p99.9 stays near 30 ms and a connection can still be starved for a full second. This predates Phase 10A.
- Volatile SET did not gain clearly from grouping. Its longer time under the lock is a likely reason, but this was not examined.
- Clients that wait for each reply before sending the next command gain nothing.
