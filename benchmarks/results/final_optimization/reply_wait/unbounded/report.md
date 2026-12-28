# Final optimization, before and after

18 validated runs of 3000 ms on 12th Gen Intel(R) Core(TM) i5-12450H, Windows-11-10.0.26300-SP0. 12,886,208 commands, 0 failed.

Before is `629b01a0b6`, after is `WORKTREE`. Both versions face the same load generator binary, seed and options.

Values are medians across repetitions. Ratios divide after by before within each repetition, then show the median and [lowest, highest]. A `~` means the before and after runs overlap, so the difference is not established. Latency is per batch, so at depth 16 it covers 16 commands.

[Environment](environment.json) · [Runs](runs.csv) · [Workers](workers.csv) · [Stage timings](stages.csv) · [Scenario comparison](scenarios.csv) · [Stage comparison](stage_comparison.csv)

![Throughput ratio](throughput_ratio.svg)

![Latency ratios](latency_ratio.svg)

![Throughput](throughput.svg)

![Stage timing ratio](stage_ratio.svg)

## Pipelined commands

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get d64 | 188,982 | 583,797 | 3.14 [2.98, 3.18] | 27.56 → 4.36 |
| set d16 | 196,864 | 433,093 | 2.20 [1.98, 2.45] | 28.99 → 7.32 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get d64 | 1,758 → 845 | 3,187 → 1,384 | 5,884 → 1,696 | 308,083 → 2,507 | 316,577 → 5,597 | 316,585 → 6,447 |
| set d16 | 474 → 276 | 788 → 532 | 1,174 → 700 | 3,547 → 998 | 311,708 → 1,519 | 313,776 → 1,960 |

## Append-only persistence

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| set aof always d16 | 1,386 | 1,619 | 1.15 [1.05, 1.20] | 368.51 → 281.28 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| set aof always d16 | 91,572 → 71,981 | 110,870 → 159,638 | 118,846 → 219,036 | 125,025 → 299,640 | 125,025 → 299,640 | 125,025 → 299,640 |

## Stages inside the server

Nanoseconds per operation on one thread, without a client. Each repetition takes the median of nine samples.

| Stage | Before ns | After ns | Ratio |
| --- | ---: | ---: | ---: |
| crc32 64 B | 275 | 79 | 0.28 [0.25, 0.32] |
| journal frame 64 B | 564 | 179 | 0.32 [0.27, 0.43] |
| crc32 1024 B | 3,121 | 670 | 0.21 [0.20, 0.34] |
| journal frame 1024 B | 3,338 | 756 | 0.23 [0.16, 0.31] |
| crc32 4096 B | 13,636 | 2,726 | 0.19 [0.18, 0.22] |
| journal frame 4096 B | 14,653 | 2,681 | 0.18 [0.17, 0.26] |
| crc32 65536 B | 190,105 | 43,545 | 0.23 [0.19, 0.28] |
| journal frame 65536 B | 283,230 | 82,811 | 0.29 [0.16, 0.36] |
| active cleanup 128 64 B | 53,324 | 59,727 | 0.93 [0.78, 1.15] ~ |
| get persistent 64 B | 479 | 484 | 1.03 [0.91, 1.03] ~ |
| set persistent 64 B | 567 | 554 | 0.99 [0.87, 1.08] ~ |
| get beside one volatile 64 B | 493 | 504 | 1.02 [0.76, 1.12] ~ |
| set beside one volatile 64 B | 572 | 568 | 1.01 [0.96, 1.04] ~ |
| get volatile 64 B | 615 | 563 | 0.83 [0.82, 1.14] ~ |
| set volatile 64 B | 1,176 | 1,134 | 0.96 [0.94, 1.02] ~ |
| get budget noeviction 64 B | 446 | 412 | 0.93 [0.87, 1.07] ~ |
| set budget noeviction 64 B | 576 | 589 | 0.98 [0.96, 1.37] ~ |
| get budget lru 64 B | 487 | 510 | 0.91 [0.84, 1.28] ~ |
| set budget lru 64 B | 657 | 703 | 1.03 [0.87, 1.07] ~ |
| get budget lfu 64 B | 630 | 517 | 0.89 [0.67, 0.99] ~ |
| set budget lfu 64 B | 669 | 698 | 1.04 [0.77, 1.13] ~ |
| set evicting lru 64 B | 1,011 | 1,063 | 1.05 [1.02, 1.14] ~ |
| set evicting lfu 64 B | 908 | 966 | 0.98 [0.95, 1.15] ~ |
| set evicting volatile ttl 64 B | 1,735 | 1,679 | 0.97 [0.95, 0.98] ~ |
| handoff mutex | 109 | 164 | 1.51 [0.87, 2.04] ~ |
| handoff dedicated | 1,454 | 1,530 | 1.05 [1.01, 1.05] ~ |
| socket mode pair | 683 | 676 | 0.97 [0.95, 1.16] ~ |
| socket send 70 B | 9,748 | 9,869 | 1.02 [0.98, 1.02] ~ |
| socket send 1120 B | 10,862 | 10,284 | 0.95 [0.92, 0.95] |
| set journal no 64 B | 3,819 | 3,789 | 0.97 [0.83, 1.46] ~ |
| set journal no 4096 B | 28,368 | 14,568 | 0.51 [0.51, 0.68] |
| set journal no 65536 B | 277,752 | 108,421 | 0.39 [0.37, 0.42] |
| set journal always 64 B | 687,470 | 567,400 | 0.99 [0.80, 0.99] ~ |
| decode get 64 B | 309 | 279 | 0.89 [0.82, 1.05] ~ |
| decode set 64 B | 446 | 421 | 0.97 [0.92, 0.97] ~ |
| decode set 1024 B | 950 | 911 | 0.97 [0.82, 1.01] ~ |
| encode bulk 64 B | 47 | 50 | 1.20 [0.92, 1.32] ~ |
| encode bulk 1024 B | 68 | 127 | 1.86 [1.28, 2.52] |
| encode bulk 16384 B | 3,135 | 2,761 | 0.88 [0.86, 0.92] |
| wall clock | 37 | 31 | 0.85 [0.82, 0.94] |
