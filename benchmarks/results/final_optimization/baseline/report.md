# Noise floor of the matched runner

168 validated runs of 1000 ms on 12th Gen Intel(R) Core(TM) i5-12450H, Windows-11-10.0.26300-SP0. 25,020,389 commands, 0 failed.

Before is `629b01a0b6`, after is `629b01a0b6`. **Both are builds of the same commit, so every difference below is measurement noise.**

Values are medians across repetitions. Ratios divide after by before within each repetition, then show the median and [lowest, highest]. A `~` means the before and after runs overlap, so the difference is not established. Latency is per batch, so at depth 16 it covers 16 commands.

[Environment](environment.json) · [Runs](runs.csv) · [Workers](workers.csv) · [Stage timings](stages.csv) · [Scenario comparison](scenarios.csv) · [Stage comparison](stage_comparison.csv)

![Throughput ratio](throughput_ratio.svg)

![Latency ratios](latency_ratio.svg)

![Throughput](throughput.svg)

![Stage timing ratio](stage_ratio.svg)

## One command per round trip

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get | 130,967 | 132,138 | 1.00 [0.98, 1.01] ~ | 38.14 → 38.31 |
| set | 132,179 | 133,456 | 1.01 [1.00, 1.04] ~ | 38.30 → 37.81 |
| get c32 | 165,010 | 165,922 | 0.97 [0.94, 1.01] ~ | 37.83 → 38.80 |
| get dedicated | 100,878 | 99,368 | 0.99 [0.96, 1.08] ~ | 54.05 → 53.14 |
| set dedicated | 100,101 | 99,126 | 1.01 [0.95, 1.03] ~ | 51.35 → 55.42 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get | 58 → 58 ~ | 84 → 83 ~ | 97 → 100 ~ | 187 → 130 ~ | 504 → 254 ~ | 2,004 → 2,040 ~ |
| set | 58 → 57 ~ | 81 → 82 ~ | 93 → 95 ~ | 140 → 130 ~ | 337 → 388 ~ | 1,725 → 2,936 ~ |
| get c32 | 82 → 76 ~ | 140 → 144 ~ | 330 → 270 ~ | 28,857 → 27,980 ~ | 105,064 → 112,392 ~ | 247,922 → 600,322 |
| get dedicated | 78 → 78 ~ | 114 → 117 ~ | 141 → 146 ~ | 194 → 226 ~ | 363 → 501 | 1,449 → 1,643 ~ |
| set dedicated | 77 → 77 ~ | 110 → 119 ~ | 141 → 148 ~ | 219 → 207 ~ | 773 → 410 ~ | 1,668 → 1,318 ~ |

## Pipelined commands

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get d4 | 216,712 | 219,609 | 1.01 [1.01, 1.01] ~ | 29.70 → 30.59 |
| get d16 | 217,177 | 263,861 | 1.08 [0.99, 1.32] ~ | 29.27 → 29.56 |
| get d64 | 277,234 | 257,738 | 0.93 [0.90, 1.01] ~ | 28.36 → 27.19 |
| set d16 | 252,241 | 259,523 | 1.03 [1.01, 1.08] ~ | 28.53 → 29.25 |
| incr d16 | 237,091 | 259,230 | 0.98 [0.95, 1.11] ~ | 28.10 → 28.44 |
| get d16 dedicated | 155,210 | 150,807 | 0.97 [0.94, 1.00] ~ | 42.94 → 43.48 |
| set d16 dedicated | 146,847 | 139,577 | 0.95 [0.95, 1.05] ~ | 45.62 → 45.86 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get d4 | 138 → 137 ~ | 199 → 201 ~ | 223 → 240 ~ | 414 → 356 ~ | 2,691 → 1,117 ~ | 8,194 → 3,951 ~ |
| get d16 | 444 → 448 ~ | 655 → 666 ~ | 780 → 795 ~ | 1,386 → 1,928 ~ | 305,467 → 2,442 ~ | 306,979 → 13,234 ~ |
| get d64 | 1,674 → 1,663 ~ | 2,539 → 2,678 ~ | 3,198 → 3,556 ~ | 3,781 → 4,853 ~ | 308,562 → 310,900 ~ | 308,562 → 310,900 ~ |
| set d16 | 454 → 454 ~ | 680 → 692 ~ | 764 → 782 ~ | 1,634 → 1,005 ~ | 5,193 → 2,755 ~ | 310,398 → 308,336 ~ |
| incr d16 | 447 → 447 ~ | 677 → 660 ~ | 746 → 749 ~ | 909 → 1,116 ~ | 1,986 → 2,427 ~ | 304,101 → 310,115 ~ |
| get d16 dedicated | 822 → 836 ~ | 976 → 1,037 ~ | 1,186 → 1,264 ~ | 1,886 → 1,861 ~ | 3,227 → 3,013 ~ | 3,227 → 3,013 ~ |
| set d16 dedicated | 871 → 888 ~ | 1,019 → 1,198 ~ | 1,136 → 1,436 ~ | 1,761 → 1,895 ~ | 2,945 → 3,556 ~ | 2,945 → 3,556 ~ |

## Volatile keys

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get volatile | 129,597 | 130,210 | 1.00 [0.96, 1.01] ~ | 35.83 → 39.12 |
| set volatile | 122,613 | 123,946 | 1.01 [0.99, 1.01] ~ | 41.41 → 42.13 |
| get volatile d16 | 248,451 | 209,534 | 0.92 [0.76, 1.08] ~ | 28.48 → 28.78 |
| set volatile d16 | 186,324 | 178,967 | 1.02 [0.96, 1.26] ~ | 32.26 → 32.51 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get volatile | 59 → 58 ~ | 84 → 91 ~ | 105 → 111 ~ | 147 → 177 ~ | 405 → 669 ~ | 4,004 → 1,520 ~ |
| set volatile | 61 → 60 ~ | 88 → 98 ~ | 114 → 124 ~ | 174 → 245 ~ | 1,664 → 858 ~ | 4,799 → 3,916 ~ |
| get volatile d16 | 452 → 455 ~ | 674 → 678 ~ | 812 → 789 ~ | 1,507 → 1,178 ~ | 7,401 → 2,924 ~ | 307,445 → 304,503 ~ |
| set volatile d16 | 526 → 515 ~ | 796 → 791 ~ | 898 → 944 ~ | 1,261 → 1,401 ~ | 3,059 → 306,326 ~ | 311,486 → 308,670 ~ |

## Memory budget and eviction

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get budget lru d16 | 254,090 | 254,256 | 1.00 [0.96, 1.27] ~ | 28.89 → 28.38 |
| set budget lru d16 | 247,554 | 233,161 | 1.00 [0.70, 1.42] ~ | 28.91 → 28.35 |
| set evicting lru d16 | 204,183 | 215,771 | 1.01 [0.41, 1.23] ~ | 31.38 → 31.79 |
| set evicting lfu d16 | 224,861 | 219,148 | 1.01 [0.90, 1.02] ~ | 31.18 → 31.68 |
| set evicting ttl d16 | 182,814 | 183,261 | 1.00 [0.97, 1.03] ~ | 35.61 → 35.76 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get budget lru d16 | 446 → 447 ~ | 671 → 700 ~ | 769 → 796 ~ | 1,206 → 1,176 ~ | 3,504 → 2,760 ~ | 314,325 → 309,888 ~ |
| set budget lru d16 | 458 → 450 ~ | 678 → 723 ~ | 766 → 925 ~ | 1,038 → 2,685 ~ | 2,463 → 4,207 ~ | 312,880 → 4,279 ~ |
| set evicting lru d16 | 493 → 511 ~ | 828 → 883 ~ | 1,115 → 1,257 ~ | 2,058 → 2,595 ~ | 3,527 → 3,650 ~ | 307,524 → 5,242 ~ |
| set evicting lfu d16 | 498 → 489 ~ | 802 → 801 ~ | 1,034 → 1,044 ~ | 1,663 → 2,012 ~ | 3,910 → 14,830 ~ | 302,592 → 302,443 ~ |
| set evicting ttl d16 | 658 → 655 ~ | 1,061 → 1,065 ~ | 1,277 → 1,310 ~ | 1,973 → 1,850 ~ | 14,870 → 2,592 ~ | 17,036 → 3,011 ~ |

## Append-only persistence

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| set aof no | 47,517 | 42,661 | 0.96 [0.90, 1.22] ~ | 68.72 → 70.74 |
| set aof everysec | 49,499 | 49,447 | 0.88 [0.87, 1.32] ~ | 63.26 → 71.72 |
| set aof always | 1,968 | 2,012 | 0.97 [0.94, 1.02] ~ | 270.53 → 177.91 |
| set aof no d16 | 51,568 | 51,249 | 0.94 [0.86, 0.99] ~ | 58.09 → 57.55 |
| set aof always d16 | 2,085 | 2,162 | 1.01 [0.78, 1.04] ~ | 244.14 → 182.67 |
| set aof no 16KiB | 14,648 | 12,740 | 0.92 [0.72, 1.06] ~ | 108.74 → 128.82 |
| set aof everysec dedicated | 54,112 | 54,390 | 1.05 [0.95, 1.08] ~ | 71.44 → 69.22 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| set aof no | 154 → 176 ~ | 367 → 396 ~ | 526 → 555 ~ | 830 → 840 ~ | 2,473 → 3,091 ~ | 2,659 → 3,330 ~ |
| set aof everysec | 142 → 139 ~ | 336 → 347 ~ | 482 → 515 ~ | 705 → 804 ~ | 23,288 → 21,061 ~ | 23,486 → 21,170 ~ |
| set aof always | 3,870 → 3,760 ~ | 5,406 → 4,932 ~ | 5,844 → 6,039 ~ | 6,689 → 16,529 ~ | 7,465 → 16,541 ~ | 7,465 → 16,541 ~ |
| set aof no d16 | 2,383 → 2,505 ~ | 3,786 → 3,627 ~ | 4,655 → 4,433 ~ | 19,946 → 9,879 ~ | 20,174 → 10,430 ~ | 20,174 → 10,430 ~ |
| set aof always d16 | 60,985 → 58,522 ~ | 67,098 → 65,669 ~ | 70,062 → 68,220 ~ | 70,698 → 71,500 ~ | 70,698 → 71,500 ~ | 70,698 → 71,500 ~ |
| set aof no 16KiB | 484 → 581 ~ | 925 → 1,160 ~ | 1,383 → 1,612 ~ | 18,204 → 2,515 ~ | 19,505 → 5,001 ~ | 19,646 → 6,233 ~ |
| set aof everysec dedicated | 133 → 131 ~ | 219 → 227 ~ | 286 → 301 ~ | 580 → 530 ~ | 18,895 → 21,811 ~ | 19,062 → 21,900 ~ |

## What each feature costs

Throughput change relative to the same workload without the feature, using medians. `always` uses 200 keys instead of 10,000.

| Feature | Before | After |
| --- | ---: | ---: |
| Volatile GET, depth 16 | +14.4% | -20.6% |
| Volatile SET, depth 16 | -26.1% | -31.0% |
| Budget with LRU, GET, depth 16 | +17.0% | -3.6% |
| Budget with LRU, SET, depth 16 | -1.9% | -10.2% |
| Evicting LRU SET, depth 16 | -19.1% | -16.9% |
| Evicting LFU SET, depth 16 | -10.9% | -15.6% |
| Evicting volatile-ttl SET, depth 16 | -27.5% | -29.4% |
| AOF no, SET | -64.1% | -68.0% |
| AOF everysec, SET | -62.6% | -62.9% |
| AOF always, SET | -98.5% | -98.5% |
| AOF no, SET, depth 16 | -79.6% | -80.3% |
| Dedicated engine, GET | -23.0% | -24.8% |
| Dedicated engine, SET | -24.3% | -25.7% |
| Dedicated engine, GET, depth 16 | -28.5% | -42.8% |
| Dedicated engine, SET, depth 16 | -41.8% | -46.2% |

## Stages inside the server

Nanoseconds per operation on one thread, without a client. Each repetition takes the median of nine samples.

| Stage | Before ns | After ns | Ratio |
| --- | ---: | ---: | ---: |
| crc32 64 B | 171 | 170 | 0.99 [0.93, 1.01] ~ |
| journal frame 64 B | 422 | 416 | 0.98 [0.97, 0.99] |
| crc32 1024 B | 1,971 | 1,994 | 1.02 [1.00, 1.02] ~ |
| journal frame 1024 B | 2,296 | 2,321 | 1.01 [1.01, 1.02] ~ |
| crc32 4096 B | 7,857 | 7,815 | 0.99 [0.97, 1.02] ~ |
| journal frame 4096 B | 8,168 | 8,265 | 1.01 [0.99, 1.03] ~ |
| crc32 65536 B | 123,112 | 123,031 | 1.01 [0.99, 1.03] ~ |
| journal frame 65536 B | 174,811 | 171,148 | 1.00 [0.98, 1.01] ~ |
| active cleanup 128 64 B | 29,454 | 27,450 | 0.92 [0.77, 1.19] ~ |
| get persistent 64 B | 157 | 159 | 1.03 [0.78, 1.42] ~ |
| set persistent 64 B | 220 | 232 | 1.06 [0.71, 1.22] ~ |
| get beside one volatile 64 B | 196 | 203 | 1.04 [0.78, 1.07] ~ |
| set beside one volatile 64 B | 252 | 266 | 1.09 [0.69, 1.09] ~ |
| get volatile 64 B | 223 | 225 | 1.08 [0.65, 1.09] ~ |
| set volatile 64 B | 674 | 633 | 0.94 [0.91, 1.10] ~ |
| get budget noeviction 64 B | 166 | 166 | 0.96 [0.86, 1.03] ~ |
| set budget noeviction 64 B | 235 | 236 | 1.00 [0.86, 1.05] ~ |
| get budget lru 64 B | 176 | 175 | 1.00 [0.85, 1.04] ~ |
| set budget lru 64 B | 254 | 256 | 1.02 [0.85, 1.08] ~ |
| get budget lfu 64 B | 180 | 173 | 0.99 [0.96, 1.00] ~ |
| set budget lfu 64 B | 270 | 257 | 0.96 [0.88, 1.01] ~ |
| set evicting lru 64 B | 477 | 473 | 0.99 [0.82, 1.08] ~ |
| set evicting lfu 64 B | 448 | 466 | 1.00 [0.94, 1.06] ~ |
| set evicting volatile ttl 64 B | 926 | 857 | 0.90 [0.90, 1.06] ~ |
| handoff mutex | 82 | 76 | 0.95 [0.91, 0.98] ~ |
| handoff dedicated | 1,107 | 1,134 | 0.96 [0.91, 1.04] ~ |
| socket mode pair | 569 | 556 | 0.98 [0.94, 0.98] |
| socket send 70 B | 6,468 | 6,387 | 0.98 [0.95, 0.99] ~ |
| socket send 1120 B | 6,703 | 6,771 | 0.96 [0.95, 1.06] ~ |
| set journal no 64 B | 2,689 | 2,566 | 0.94 [0.93, 1.03] ~ |
| set journal no 4096 B | 16,719 | 16,403 | 0.98 [0.94, 1.05] ~ |
| set journal no 65536 B | 162,398 | 161,097 | 0.99 [0.94, 1.00] ~ |
| set journal always 64 B | 321,120 | 315,735 | 0.98 [0.88, 1.02] ~ |
| decode get 64 B | 208 | 203 | 0.98 [0.96, 1.01] ~ |
| decode set 64 B | 257 | 267 | 1.07 [0.94, 1.09] ~ |
| decode set 1024 B | 538 | 518 | 0.96 [0.94, 1.02] ~ |
| encode bulk 64 B | 37 | 38 | 1.01 [1.01, 1.05] |
| encode bulk 1024 B | 60 | 57 | 1.00 [0.83, 1.25] ~ |
| encode bulk 16384 B | 1,361 | 1,372 | 0.86 [0.68, 1.51] ~ |
| wall clock | 26 | 25 | 0.93 [0.84, 1.00] |
