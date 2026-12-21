# FerrumDB storage benchmarks

For TCP throughput, batch latency and optional command lock measurements, see the [Phase 6B network benchmarks](network-benchmarks.md). Those results have their own runner and dataset. The storage baseline below remains independent.

Phase 4D measures the public storage API on one thread in one process. The harness does no TCP, RESP, command dispatch, persistence or concurrent work. These measurements apply to this build and these fixtures.

[All measurements and confidence intervals](../benchmarks/results/storage_baseline.csv) · [Workloads](../benches/storage.rs) · [Shared fixtures](../benches/common/mod.rs) · [CSV exporter](../benchmarks/export.py)

## Reproduce the measurements

Run from the repository root. Use an otherwise idle machine with at least a few hundred MiB free for fixtures in addition to build and OS needs. Keep the default target directory and Criterion home. Even filtered runs construct the validation fixtures, including one million keys. The benchmark has its own entry point with Cargo's test harness disabled.

### Local validation

The first command runs all correctness checks with a single iteration per case. The second samples one case from each group. This shorter profile discards its baseline and skips charts. Keep the filter in single quotes in PowerShell or a POSIX shell.

```sh
cargo bench --bench storage -- --test
cargo bench --bench storage -- '^(A_basic/nx_success|B_scale/get_hit_shuffled/10000$|C_payload/get_copy/1024$|D_multi/mget_present/100$|E_integer/incr/width|F_append/spare/16$|G_accounting/stats/10000$|H_hashmap/insert|I_mixed/read_pct/50)' --warm-up-time 0.1 --measurement-time 0.2 --sample-size 10 --nresamples 1000 --noplot --discard-baseline
```

### Full profile

```sh
cargo bench --bench storage -- --save-baseline phase4d --plotting-backend plotters
python benchmarks/export.py
```

The full command runs every case. Wait for a successful exit before exporting. Use the exact options above for comparable results. Avoid reusing the name `phase4d` for filtered or custom runs. Criterion retains older files on disk, so an interrupted rerun could otherwise mix runs. To study one case separately, use e.g. `cargo bench --bench storage -- 'B_scale/get_hit_shuffled/1000000$' --discard-baseline --noplot`.

For six charts and a searchable table, run `python benchmarks/report.py` on the published CSV or `python benchmarks/report.py target/storage_baseline.csv` on the new export. Open `target/storage-report.html` locally. The self-contained report uses the Python standard library and needs no server.

Open `target/criterion/report/index.html` for Criterion's HTML reports and SVG plots. The Python 3 standard-library exporter reads the named `phase4d` JSON files and `target/storage-datasets.csv`. It checks all group counts, unique identifiers, throughput units, 40 flat samples, 95% confidence level and the mean recomputed from raw timings. It writes `target/storage_baseline.csv` by default so a local run preserves the published data. To publish a reviewed run, use `python benchmarks/export.py --output benchmarks/results/storage_baseline.csv` and update the environment and tables together.

## Measurement record

| Setting | Recorded value |
| --- | --- |
| Source | `8dcf1b43642b1cb1bb237b9776bfb49c09417a2b` with uncommitted Phase 4D harness and Cargo changes. Production sources unchanged |
| Host | Intel Core i5-12450H, 8 cores, 12 logical processors, 16 GiB installed RAM |
| OS | Windows 11 Home, build 26300, x86-64 |
| Compiler | rustc 1.100.1 (`20ddd0171`), LLVM 23.1.5, Cargo 1.100.1 (`3acc79c0c`), Rust 2024 |
| Target | `x86_64-pc-windows-msvc`, optimized Cargo bench profile, default code generation |
| Tools | Criterion.rs 0.7.0 with Plotters, Python 3.14.3 for export. Criterion and proptest are development dependencies |
| Full run | 2026-12-19, 149 workload cases plus 4 controls, 40 samples each, flat sampling, 500 ms warm-up and 2 s measurement target per case |
| Estimates | Arithmetic mean of per-sample elapsed nanoseconds divided by iterations, 95% bootstrap confidence interval, 20,000 resamples |

Flat sampling uses equal iteration counts within a case. Criterion estimates iteration counts using wall time, including untimed fixture work. The measured interval can be much shorter than two seconds for setup-heavy cases. The CSV includes both the requested duration and the sum of timed intervals. The interval estimates uncertainty in the **mean** on this run. It provides no individual-request latency percentiles. Rates are reciprocals of the point estimates. No control time has been subtracted.

### Fixture and timing rules

- All keys are 16 binary bytes. A unique little-endian ID and a big-endian multiplicative sequence form each key. Hits use IDs `0..n`, misses `n..2n`. Fisher–Yates with xorshift64 seed `0x4f52455354444231` generates the order before timing. Key generation, shuffling and validation are outside the measured interval. Rust's default `RandomState` still varies across maps and runs.
- `iter` times repeated reads, the access cursor, result consumption and any result destruction. `std::hint::black_box` protects inputs and outputs. Borrowed GET returns a reference without copying payload bytes. GET copy allocates a fresh vector, copies the full value and drops that vector. MGET allocates and drops the result vector of optional references.
- `iter_custom` times bounded mutation loops using `Instant`. Preparation, restoration, verification, setup vectors and their final deallocation stay outside the clock. The timed interval includes input traversal, moving ownership, hashing, internal allocation, counters, disposal of rejected inputs, and dropping replaced or removed values. The MSET input vector itself moves into the API and is destroyed there. No printing or file access is timed.
- A block usually contains 128 operations. Smaller fixtures cap block size. Partial blocks time exactly the remaining operations. Test-mode calls and checks around the timed blocks verify membership, values, lengths, counters, error results and capacity behavior. Insertions target distinct absent keys that are removed after timing. Deletions restore distinct present keys afterward. The map can retain capacity between blocks. This tests reuse under bounded churn, excluding cold map creation.
- `iter_batched` prepares owned pairs for the scaling overwrite in groups of at most 128. Old values are consumed and dropped in the timed closure. `iter_batched_ref` borrows one prepared input vector per mixed trace. It drops the drained vector after the trace timer stops.
- In the CSV, `parameter` is the final Criterion ID component. `entries` gives the starting fixture size, `value_bytes` the reference payload or initial integer width, and `input_bytes` the new payload or suffix. Missing integer and APPEND targets begin with zero bytes. `mean_ns` and bounds measure an entire iteration. `ns_per_item` and `items_per_second` use the stated item unit. Only GET copy reports copied bytes per second. Warm-up, target time and resample count describe the full configuration in the source.

## Results

All tables use the full run. Times are rounded for readability. The [CSV](../benchmarks/results/storage_baseline.csv) gives unscaled means and both confidence bounds in nanoseconds for every row.

### Measurement controls

| Control | Mean [95% CI] in ns |
| --- | ---: |
| Cursor and borrowed input | 1.02 [1.01–1.04] |
| Copy precomputed snapshot | 1.08 [1.05–1.12] |
| Clock and loop per item, width 16 | 2.48 [2.33–2.63] |
| Clock and loop per item, width 128 | 0.67 [0.65–0.69] |

The cursor control cycles over borrowed keys and returns the input pointer. Block controls time an otherwise empty loop with a black-box input and one timer per block. The copy control consumes a precomputed snapshot. These indicate the scale of harness effects, especially for snapshots. They cannot measure each workload's precise overhead.

### A and H · Single-key operations and raw map

Both use 10,000 keys, 64-byte initial values, shuffled probes and preallocated owned inputs. All keys and values are binary. NX succeeds on absent keys and XX succeeds on present keys. Failed conditions consume and drop their incoming buffers. Unequal overwrites restore 64 bytes per touched key between blocks.

| Operation | Store mean [95% CI] in ns | Store Mops/s | Raw map mean [95% CI] in ns |
| --- | ---: | ---: | ---: |
| GET hit | 40.81 [37.53–44.02] | 24.50 | 40.14 [37.46–42.78] |
| GET miss | 28.44 [26.90–29.87] | 35.16 | 23.65 [22.27–25.00] |
| SET new | 88.74 [82.57–95.80] | 11.27 | 47.40 [44.63–50.13] |
| SET 64 → 64 B | 168.37 [161.34–174.95] | 5.94 | 111.41 [105.68–116.86] |
| DELETE hit | 138.35 [128.42–148.18] | 7.23 | 108.30 [100.54–115.83] |
| DELETE miss | 33.92 [32.12–35.59] | 29.48 | — |
| Contains hit | 39.80 [37.55–41.84] | 25.13 | — |
| Contains miss | 29.79 [28.47–31.03] | 33.57 | — |
| SET 64 → 16 B | 181.82 [167.94–195.83] | 5.50 | — |
| SET 64 → 256 B | 156.49 [149.04–163.10] | 6.39 | — |
| SET NX applied | 83.01 [81.05–84.81] | 12.05 | — |
| SET NX rejected | 114.04 [107.99–119.39] | 8.77 | — |
| SET XX applied | 136.31 [133.90–138.70] | 7.34 | — |
| SET XX rejected | 93.42 [91.67–95.21] | 10.70 | — |

The reference is a benchmark-only `HashMap<Vec<u8>, Vec<u8>>` using the same driver as `Store` for five operations. Both use default hashing, matching insertion order, key distribution, input preparation, returned-value handling and destruction boundaries. Each table has its own randomized hash state. The trials run at different times. A dash marks an operation outside the five-case comparison.

The GET hit means differed by 0.67 ns with overlapping intervals. The largest absolute gap among matched mutations was the equal-size overwrite, 168.37 ns for Store and 111.41 ns for the raw map. The insertion means were 88.74 and 47.40 ns. These differences describe whole implementations in this run. They warrant profiling the write paths with interleaved comparisons before proposing a change.

**Isolated accounting overhead remains unmeasured.** All Store mutation rows include accounting. The raw map also differs in value representation, entry handling and API paths. A source comparison with Phase 4B (`3a7cfb3`) shows that SET changed from `insert` to an entry helper and DELETE from `remove` to `remove_entry`. A revision comparison would combine these changes with counter maintenance. No production switches or historical checkouts were used.

### B and G · Dataset scaling and statistics

The scaling and snapshot fixtures have the same insertion order and 64-byte payloads. The snapshot fixture records the following counts via `Store::stats()`. Map capacity counts entries. Buffer capacity sums retained key and value vectors. Neither includes the map's allocation or allocator overhead.

| Keys | Logical B | Buffer B | Map capacity | Snapshot mean [95% CI] in ns |
| --- | ---: | ---: | ---: | ---: |
| 1,000 | 80,000 | 80,000 | 1,792 | 1.92 [1.88–1.95] |
| 10,000 | 800,000 | 800,000 | 14,336 | 1.95 [1.91–1.98] |
| 100,000 | 8,000,000 | 8,000,000 | 114,688 | 1.91 [1.87–1.95] |
| 1,000,000 | 80,000,000 | 80,000,000 | 1,835,008 | 1.94 [1.91–1.97] |

For the million-key preflight, key and value data need about 76.3 MiB and the two probe arrays about 30.5 MiB. A planning allowance of roughly 100 MiB for about two million buckets with two 24-byte vector headers plus control bytes gives about 207 MiB before temporary growth and allocation overhead. Peak RSS was not measured. About 4.68 GiB of physical memory was available at the resource check. The harness holds one large store at a time. All four sizes ran.

Mean ns per operation follow. A hot probe repeats one key. A shuffled probe cycles over a permutation spanning the dataset, preserving its cursor between samples. Overwrite also traverses the shuffled order. A and B use different timing loops for overwrite, so compare sizes within B.

| Keys | GET hit hot | GET miss hot | Contains hit hot | GET hit shuffled | GET miss shuffled | Contains hit shuffled | Overwrite |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1,000 | 31.67 | 26.31 | 31.16 | 36.29 | 24.91 | 32.42 | 78.24 |
| 10,000 | 27.20 | 23.64 | 26.61 | 37.48 | 27.24 | 40.18 | 124.10 |
| 100,000 | 27.77 | 23.69 | 24.88 | 136.17 | 43.71 | 164.92 | 339.51 |
| 1,000,000 | 26.53 | 24.95 | 25.60 | 332.52 | 57.81 | 304.56 | 681.55 |

Shuffled GET hits rose from 36.29 ns at 1,000 keys to 332.52 ns at one million. Hot hits stayed between 26 and 32 ns. The largest shuffled hit case performed 5,726,240 timed probes and averaged about 12.5 times the repeated-key latency. The gap is specific to the access pattern. The timed work includes reading the probe array, hashing and table lookup. This run collected neither hardware counters nor allocator traces. The contributions of cache locality, memory access and hash collisions remain open questions.

Snapshot means ranged from 1.91 to 1.95 ns over a thousandfold increase in keys. The 1.08 ns copy control puts these small results in context. Source inspection of [Store::stats](../src/storage/stats.rs) confirms the implementation reads map length and capacity plus precomputed fields without iterating entries. The scaling series is consistent with that design.

### C · Payload scaling

The fixture caps the initial payload total at 16 MiB and uses at most 1,024 keys. GET copy includes allocation, copying and destruction. Insert moves an owned vector. Replacement also drops the previous one. APPEND starts with a full vector and adds a suffix of the same size, so the final length doubles. Byte rates refer only to explicitly copied payload bytes.

| Payload | Keys | GET borrowed | GET copy | Copy GiB/s | Replace | Insert | APPEND |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 16 B | 1,024 | 28.13 ns | 91.84 ns | 0.16 | 111.52 ns | 53.77 ns | 164.42 ns |
| 128 B | 1,024 | 33.29 ns | 94.54 ns | 1.26 | 97.99 ns | 57.56 ns | 170.23 ns |
| 1 KiB | 1,024 | 29.20 ns | 128.40 ns | 7.43 | 123.23 ns | 53.96 ns | 285.10 ns |
| 16 KiB | 1,024 | 34.14 ns | 1.568 µs | 9.73 | 328.56 ns | 69.03 ns | 5.636 µs |
| 1 MiB | 16 | 28.05 ns | 394.633 µs | 2.47 | 66.251 µs | 209.01 ns | 665.562 µs |

At 1 MiB, borrowing took 28.05 ns. Copying and dropping the result took 394.63 µs. The two calls deliver different outputs. The 1 MiB row uses just 16 keys, so cross-row differences also reflect working set size. The 1 MiB insertion mean covers 6,040 moves into the map over only 1.26 ms of aggregate timed work. Input allocation and filling dominate the untimed portion of that case. Treat its short timed interval with particular caution.

### D · Multi-key operations

Each cell shows **µs per complete batch / ns per input key / million keys per second**. A batch remains one API call. The denominator counts input positions, including duplicates and misses.

| Keys | Pattern | MGET | MSET | DELETE MANY | EXISTS |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | present | 0.098 / 97.6 / 10.25 | 0.128 / 128.1 / 7.81 | 0.097 / 97.4 / 10.26 | 0.033 / 33.2 / 30.12 |
| 10 | present | 0.334 / 33.4 / 29.94 | 0.926 / 92.6 / 10.80 | 0.920 / 92.0 / 10.87 | 0.303 / 30.3 / 32.97 |
| 10 | half missing | 0.361 / 36.1 / 27.71 | 0.826 / 82.6 / 12.10 | 0.490 / 49.0 / 20.42 | 0.267 / 26.7 / 37.45 |
| 10 | duplicates | 0.346 / 34.6 / 28.90 | 0.924 / 92.4 / 10.83 | 0.551 / 55.1 / 18.14 | 0.288 / 28.8 / 34.72 |
| 100 | present | 3.419 / 34.2 / 29.25 | 9.253 / 92.5 / 10.81 | 8.878 / 88.8 / 11.26 | 2.735 / 27.3 / 36.56 |
| 100 | half missing | 2.597 / 26.0 / 38.50 | 7.047 / 70.5 / 14.19 | 5.494 / 54.9 / 18.20 | 2.635 / 26.4 / 37.95 |
| 100 | duplicates | 3.042 / 30.4 / 32.87 | 8.673 / 86.7 / 11.53 | 5.755 / 57.5 / 17.38 | 2.689 / 26.9 / 37.20 |
| 1,000 | present | 36.047 / 36.0 / 27.74 | 103.300 / 103.3 / 9.68 | 89.002 / 89.0 / 11.24 | 32.685 / 32.7 / 30.60 |
| 1,000 | half missing | 29.872 / 29.9 / 33.48 | 65.966 / 66.0 / 15.16 | 57.750 / 57.8 / 17.32 | 28.937 / 28.9 / 34.56 |
| 1,000 | duplicates | 29.889 / 29.9 / 33.46 | 88.209 / 88.2 / 11.34 | 55.167 / 55.2 / 18.13 | 28.823 / 28.8 / 34.69 |

The store starts with 10,000 keys holding 64-byte values. Each case repeats a fixed set of disjoint batches drawn from a shuffled prefix, covering `ceil(128 / batch_size) × batch_size` input positions per full block. Half-missing batches alternate hits and misses. Duplicate batches repeat each present key twice. EXISTS counts both occurrences and DELETE MANY removes each key once. MSET overwrites present keys, inserts the absent half when applicable and applies duplicate pairs in order. The harness removes new keys or restores deleted entries between blocks.

For present keys, the mean fell from 97.57 ns per key for one MGET input to 33.41 ns at ten inputs and rose to 36.05 ns at 1,000. The best measured rate in this series was 29.94 million input keys/s at ten. This curve alone cannot separate fixed call costs from changes in the active key subset.

### E · Integer updates

Mean ns per update follow. Each block resets up to 128 shuffled target keys. Missing inputs use a disjoint range beside 128 background keys. A partial block can leave keys outside that block untouched until their next reset, with a maximum of 256 entries. Each measured missing key is absent when called. The transition crosses a decimal width boundary in both directions. The overflow cases start at `i64::MAX` for addition and `i64::MIN` for subtraction.

| Start | INCR | DECR | INCRBY 7 | DECRBY 7 |
| --- | ---: | ---: | ---: | ---: |
| 42 | 136.58 | 152.78 | 143.44 | 150.07 |
| 123456789012345678 | 164.52 | 167.78 | 196.08 | 163.69 |
| Absent | 94.28 | 97.29 | 95.59 | 92.73 |
| 99 up or 100 down | 127.45 | 158.55 | 146.52 | 139.11 |
| Invalid `1x` | 74.12 | 70.06 | 68.69 | 72.10 |
| Signed limit | 83.91 | 89.79 | 93.32 | 81.62 |

INCR averaged 136.58 ns on `42` and 164.52 ns on the 18-digit input. Rejecting `1x` took 74.12 ns. A successful update includes a hash lookup, decimal validation and parsing when present, checked arithmetic, formatting, allocation, replacement and accounting. Invalid text and overflow take rejection paths without committing a new value. These timings cover whole calls. They do not separate parsing from formatting or allocation.

### F · APPEND capacity

The prefix is 64 bytes where present. Each timed operation gets a prepared binary suffix. The harness restores the initial vector or missing state outside timing. It checks the resulting bytes and inspects actual vector capacities before and after an untimed probe.

| Suffix | Missing (ns) | Spare (ns) | Growth (ns) | Spare capacity B | Growth capacity B |
| --- | ---: | ---: | ---: | ---: | ---: |
| 16 B | 54.15 | 82.29 | 171.78 | 80 → 80 | 64 → 128 |
| 16 KiB | 69.07 | 1,602.00 | 2,543.75 | 16,448 → 16,448 | 64 → 16,448 |

Missing keys adopted the suffix with capacities of 16 and 16,384 bytes respectively. The C probes grew from 16 to 32, 128 to 256, 1,024 to 2,048, 16,384 to 32,768 and 1,048,576 to 2,097,152 bytes. These are observations for this build. Capacity growth need not relocate a buffer, and the harness assumes no growth factor.

Spare capacity reduced the mean from 171.78 to 82.29 ns with a 16-byte suffix and from 2.54 to 1.60 µs with a 16 KiB suffix. Growth cases must obtain more capacity, while both present-key paths copy the suffix and dispose of its input buffer. Separating allocator work from any copying of the old prefix would require further instrumentation.

### I · Mixed operations

Each trace visits all 10,000 existing keys in a seeded permutation. A second shuffle using the seed XOR `0xbeef` places the exact numbers of reads and writes. Every GET hits and every SET overwrites a 64-byte value. The keyspace stays fixed. Timings include trace traversal, branching, API calls and disposal of replaced values. Input allocation and trace generation are excluded.

| Reads / writes | Trace mean [95% CI] in ms | ns/op | Mops/s |
| --- | ---: | ---: | ---: |
| 95% / 5% | 0.468 [0.441–0.494] | 46.82 | 21.36 |
| 50% / 50% | 0.938 [0.875–0.997] | 93.79 | 10.66 |
| 20% / 80% | 1.096 [1.024–1.170] | 109.62 | 9.12 |

The measured rate fell from 21.36 to 9.12 million operations/s as writes increased from 5% to 80%. These rates describe the prepared traces only. They exclude client input preparation and say nothing about serving multiple connections.

## Limitations and next experiments

- These are sequential measurements from one machine, run in a fixed order without CPU pinning or power changes. Scheduler activity, background load, processor frequency and randomized table layout can vary. Within-run intervals omit that between-run variation. Repeat with interleaved order and independent processes before interpreting small differences.
- Profile the shuffled hit and overwrite workloads at 10,000, 100,000 and one million keys. Vary the active key subset independently of map size and inspect hardware events before attributing the differences to caches or hashing.
- Measure a copy into a reusable buffer alongside the allocating copy, then compare it with a consuming application path. Test realistic size distributions before reserving APPEND space. Extra capacity consumes memory while idle.
- Compare parsing, formatting and value replacement in explicit sub-benchmarks. To isolate accounting, design a benchmark-only matched pair with identical map and entry paths and verify the generated code and mutation outcomes before interpreting a difference.
- There are no Redis server, network, concurrent-client or end-to-end throughput measurements here. No production optimization was made in this phase.
