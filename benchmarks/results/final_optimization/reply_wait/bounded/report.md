# Final optimization, before and after

18 validated runs of 3000 ms on 12th Gen Intel(R) Core(TM) i5-12450H, Windows-11-10.0.26300-SP0. 12,771,248 commands, 0 failed.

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
| get d64 | 195,150 | 593,642 | 3.03 [2.97, 3.06] | 27.73 → 5.43 |
| set d16 | 196,725 | 441,394 | 2.08 [1.83, 2.31] | 28.49 → 7.79 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get d64 | 1,800 → 822 | 3,742 → 1,518 | 6,591 → 1,891 | 304,165 → 2,588 | 316,349 → 4,537 | 316,349 → 6,350 |
| set d16 | 479 → 261 | 843 → 557 | 1,521 → 746 | 4,667 → 1,128 | 311,833 → 3,809 | 314,033 → 10,746 |

## Append-only persistence

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| set aof always d16 | 1,289 | 1,392 | 1.16 [1.03, 1.20] | 434.91 → 325.52 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| set aof always d16 | 99,250 → 90,239 | 116,826 → 122,700 ~ | 124,316 → 144,058 ~ | 132,993 → 156,169 ~ | 132,993 → 156,169 ~ | 132,993 → 156,169 ~ |

## Stages inside the server

Nanoseconds per operation on one thread, without a client. Each repetition takes the median of nine samples.

| Stage | Before ns | After ns | Ratio |
| --- | ---: | ---: | ---: |
| crc32 64 B | 276 | 71 | 0.26 [0.22, 0.36] |
| journal frame 64 B | 583 | 185 | 0.32 [0.30, 0.34] |
| crc32 1024 B | 3,175 | 769 | 0.24 [0.22, 0.29] |
| journal frame 1024 B | 3,220 | 812 | 0.22 [0.22, 0.26] |
| crc32 4096 B | 11,728 | 2,374 | 0.20 [0.17, 0.25] |
| journal frame 4096 B | 13,669 | 3,132 | 0.20 [0.20, 0.26] |
| crc32 65536 B | 177,380 | 44,370 | 0.25 [0.23, 0.26] |
| journal frame 65536 B | 256,203 | 44,017 | 0.18 [0.17, 0.34] |
| active cleanup 128 64 B | 52,277 | 46,600 | 0.94 [0.88, 0.99] ~ |
| get persistent 64 B | 547 | 411 | 0.83 [0.62, 0.90] ~ |
| set persistent 64 B | 532 | 598 | 1.06 [0.99, 1.12] ~ |
| get beside one volatile 64 B | 466 | 519 | 1.09 [1.08, 1.11] ~ |
| set beside one volatile 64 B | 554 | 575 | 1.06 [1.04, 1.10] |
| get volatile 64 B | 603 | 543 | 1.07 [0.89, 1.10] ~ |
| set volatile 64 B | 1,166 | 1,198 | 1.03 [1.01, 1.05] ~ |
| get budget noeviction 64 B | 448 | 461 | 1.04 [1.01, 1.06] ~ |
| set budget noeviction 64 B | 580 | 557 | 0.89 [0.88, 1.15] ~ |
| get budget lru 64 B | 513 | 462 | 0.90 [0.87, 0.97] ~ |
| set budget lru 64 B | 644 | 598 | 0.92 [0.90, 1.06] ~ |
| get budget lfu 64 B | 536 | 513 | 0.96 [0.91, 1.00] ~ |
| set budget lfu 64 B | 695 | 677 | 1.05 [0.71, 1.06] ~ |
| set evicting lru 64 B | 954 | 968 | 0.96 [0.88, 1.04] ~ |
| set evicting lfu 64 B | 916 | 943 | 1.03 [0.86, 1.11] ~ |
| set evicting volatile ttl 64 B | 1,539 | 1,552 | 1.06 [0.91, 1.09] ~ |
| handoff mutex | 134 | 136 | 1.02 [0.64, 1.16] ~ |
| handoff dedicated | 1,518 | 1,557 | 1.05 [0.85, 1.05] ~ |
| socket mode pair | 672 | 676 | 1.00 [0.94, 1.02] ~ |
| socket send 70 B | 9,143 | 9,523 | 1.03 [0.94, 1.08] ~ |
| socket send 1120 B | 9,918 | 10,145 | 1.05 [0.96, 1.06] ~ |
| set journal no 64 B | 4,034 | 5,212 | 1.64 [0.75, 1.64] ~ |
| set journal no 4096 B | 25,069 | 15,667 | 0.57 [0.56, 0.62] |
| set journal no 65536 B | 275,291 | 121,439 | 0.44 [0.42, 0.46] |
| set journal always 64 B | 686,230 | 568,225 | 0.83 [0.83, 0.94] |
| decode get 64 B | 311 | 332 | 1.00 [0.99, 1.27] ~ |
| decode set 64 B | 458 | 416 | 0.96 [0.85, 1.00] ~ |
| decode set 1024 B | 976 | 1,171 | 1.10 [1.03, 1.28] ~ |
| encode bulk 64 B | 74 | 52 | 0.61 [0.58, 1.23] ~ |
| encode bulk 1024 B | 100 | 115 | 1.23 [0.42, 1.74] ~ |
| encode bulk 16384 B | 3,674 | 3,309 | 0.95 [0.78, 1.09] ~ |
| wall clock | 33 | 33 | 1.00 [0.92, 1.22] ~ |
