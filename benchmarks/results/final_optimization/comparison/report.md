# Final optimization, before and after

280 validated runs of 1000 ms on 12th Gen Intel(R) Core(TM) i5-12450H, Windows-11-10.0.26300-SP0. 47,585,912 commands, 0 failed.

Before is `629b01a0b6`, after is `WORKTREE`. Both versions face the same load generator binary, seed and options.

Values are medians across repetitions. Ratios divide after by before within each repetition, then show the median and [lowest, highest]. A `~` means the before and after runs overlap, so the difference is not established. Latency is per batch, so at depth 16 it covers 16 commands.

[Environment](environment.json) · [Runs](runs.csv) · [Workers](workers.csv) · [Stage timings](stages.csv) · [Scenario comparison](scenarios.csv) · [Stage comparison](stage_comparison.csv)

![Throughput ratio](throughput_ratio.svg)

![Latency ratios](latency_ratio.svg)

![Throughput](throughput.svg)

![Stage timing ratio](stage_ratio.svg)

## One command per round trip

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get | 117,638 | 119,581 | 1.02 [0.93, 1.58] ~ | 40.91 → 36.06 |
| set | 116,272 | 118,742 | 0.99 [0.98, 1.02] ~ | 38.80 → 38.20 |
| get c32 | 155,311 | 152,818 | 1.01 [0.97, 1.04] ~ | 38.78 → 38.39 |
| get dedicated | 80,190 | 75,875 | 0.97 [0.48, 1.98] ~ | 56.88 → 51.78 |
| set dedicated | 80,737 | 78,377 | 0.98 [0.74, 0.99] ~ | 53.47 → 53.81 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get | 64 → 62 ~ | 95 → 98 ~ | 116 → 123 ~ | 222 → 282 ~ | 476 → 884 ~ | 3,109 → 3,182 ~ |
| set | 64 → 65 ~ | 97 → 94 ~ | 122 → 119 ~ | 270 → 234 ~ | 734 → 639 ~ | 1,884 → 2,676 ~ |
| get c32 | 81 → 87 ~ | 144 → 154 ~ | 312 → 314 ~ | 28,765 → 34,346 ~ | 90,861 → 97,632 ~ | 788,168 → 393,580 ~ |
| get dedicated | 95 → 99 ~ | 147 → 161 ~ | 182 → 206 ~ | 314 → 362 ~ | 844 → 1,128 ~ | 1,349 → 4,412 ~ |
| set dedicated | 93 → 97 ~ | 146 → 156 ~ | 189 → 211 ~ | 440 → 390 ~ | 669 → 635 ~ | 3,461 → 984 ~ |

## Pipelined commands

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get d4 | 204,880 | 406,028 | 2.01 [1.80, 3.05] | 29.43 → 11.20 |
| get d16 | 207,905 | 628,007 | 3.20 [2.95, 4.34] | 29.49 → 6.09 |
| get d64 | 176,483 | 521,697 | 2.96 [2.34, 4.54] | 30.42 → 7.16 |
| set d16 | 187,137 | 445,625 | 2.25 [1.73, 2.83] | 29.09 → 7.92 |
| incr d16 | 164,317 | 636,057 | 3.75 [3.55, 6.24] | 31.19 → 5.78 |
| get d16 dedicated | 107,426 | 183,597 | 1.77 [1.25, 1.86] | 47.29 → 21.51 |
| set d16 dedicated | 95,025 | 159,394 | 1.57 [1.33, 3.82] | 62.39 → 21.54 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get d4 | 136 → 73 | 232 → 121 | 320 → 170 | 711 → 320 | 2,668 → 1,132 ~ | 304,360 → 3,181 ~ |
| get d16 | 474 → 176 | 851 → 415 | 1,189 → 573 ~ | 3,413 → 802 ~ | 309,330 → 3,092 | 311,306 → 3,928 |
| get d64 | 1,859 → 884 | 3,554 → 1,781 | 5,974 → 2,265 | 311,102 → 4,567 | 315,842 → 13,717 | 315,842 → 13,717 |
| set d16 | 451 → 266 | 772 → 536 ~ | 1,081 → 717 ~ | 3,208 → 1,156 | 311,391 → 1,743 | 312,410 → 1,942 |
| incr d16 | 503 → 191 | 842 → 337 | 1,529 → 454 | 3,660 → 670 | 312,419 → 1,223 | 314,572 → 2,625 |
| get d16 dedicated | 1,115 → 657 | 1,682 → 1,022 ~ | 2,695 → 1,341 ~ | 3,409 → 2,222 ~ | 8,456 → 2,648 ~ | 8,456 → 5,707 ~ |
| set d16 dedicated | 1,280 → 759 | 1,741 → 1,117 ~ | 2,843 → 1,442 ~ | 4,700 → 2,577 ~ | 5,890 → 3,424 ~ | 5,890 → 3,440 ~ |

## Volatile keys

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get volatile | 115,050 | 116,130 | 1.08 [0.80, 1.12] ~ | 40.28 → 38.94 |
| set volatile | 110,225 | 107,415 | 1.01 [0.94, 1.09] ~ | 44.51 → 43.26 |
| get volatile d16 | 194,442 | 480,475 | 2.47 [2.23, 3.34] | 30.51 → 6.65 |
| set volatile d16 | 169,208 | 199,140 | 1.07 [0.41, 2.25] ~ | 38.27 → 14.21 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get volatile | 64 → 65 ~ | 104 → 97 ~ | 129 → 120 ~ | 240 → 264 ~ | 918 → 710 ~ | 3,176 → 3,583 ~ |
| set volatile | 67 → 70 ~ | 109 → 108 ~ | 145 → 145 ~ | 278 → 334 ~ | 905 → 733 ~ | 2,504 → 2,390 ~ |
| get volatile d16 | 488 → 242 | 817 → 513 | 1,314 → 697 | 3,782 → 1,278 | 308,917 → 3,470 ~ | 313,634 → 6,407 |
| set volatile d16 | 658 → 610 ~ | 1,292 → 1,073 ~ | 2,136 → 1,308 ~ | 7,247 → 1,679 ~ | 20,974 → 2,208 | 309,652 → 3,167 |

## Memory budget and eviction

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| get budget lru d16 | 213,583 | 523,169 | 2.46 [2.25, 4.87] | 29.24 → 6.66 |
| set budget lru d16 | 190,885 | 342,657 | 1.78 [1.22, 2.27] | 31.40 → 9.19 |
| set evicting lru d16 | 163,919 | 252,911 | 1.23 [1.18, 2.07] ~ | 32.35 → 11.98 |
| set evicting lfu d16 | 169,360 | 284,933 | 1.66 [1.27, 2.14] ~ | 35.22 → 10.19 |
| set evicting ttl d16 | 139,865 | 173,914 | 1.21 [1.02, 1.95] ~ | 37.90 → 14.79 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| get budget lru d16 | 490 → 224 | 869 → 472 | 1,464 → 627 | 4,332 → 906 | 309,463 → 1,529 | 313,909 → 2,565 |
| set budget lru d16 | 508 → 338 ~ | 849 → 686 ~ | 1,334 → 1,009 ~ | 3,327 → 1,603 | 306,352 → 2,024 | 314,930 → 2,112 |
| set evicting lru d16 | 550 → 470 ~ | 986 → 897 ~ | 2,187 → 1,121 ~ | 5,052 → 1,537 ~ | 306,972 → 2,174 ~ | 308,304 → 4,895 ~ |
| set evicting lfu d16 | 613 → 432 ~ | 1,109 → 756 ~ | 1,663 → 960 ~ | 5,245 → 1,335 | 302,822 → 2,576 ~ | 311,661 → 2,680 |
| set evicting ttl d16 | 692 → 702 ~ | 1,229 → 1,165 ~ | 1,702 → 1,455 ~ | 3,276 → 2,304 ~ | 12,599 → 2,799 ~ | 12,599 → 2,926 ~ |

## Append-only persistence

| Scenario | Before /s | After /s | Ratio | Server CPU µs per command |
| --- | ---: | ---: | ---: | ---: |
| set aof no | 48,413 | 50,196 | 1.02 [0.95, 1.20] ~ | 65.55 → 66.21 |
| set aof everysec | 50,055 | 51,064 | 1.06 [0.74, 1.46] ~ | 66.47 → 62.61 |
| set aof always | 1,484 | 1,402 | 1.06 [0.65, 1.16] ~ | 381.60 → 420.71 |
| set aof no d16 | 54,648 | 71,852 | 1.34 [0.74, 1.47] ~ | 54.40 → 28.18 |
| set aof always d16 | 1,446 | 1,456 | 1.11 [0.69, 1.28] ~ | 405.17 → 370.07 |
| set aof no 16KiB | 9,803 | 16,045 | 1.67 [1.57, 1.72] | 171.65 → 125.64 |
| set aof everysec dedicated | 49,224 | 54,144 | 1.08 [0.50, 2.32] ~ | 72.44 → 66.71 |

| Latency µs | p50 | p95 | p99 | p99.9 | p99.99 | Median max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| set aof no | 144 → 141 ~ | 346 → 331 ~ | 505 → 477 ~ | 818 → 736 ~ | 17,180 → 17,006 ~ | 18,842 → 17,395 ~ |
| set aof everysec | 140 → 128 ~ | 328 → 329 ~ | 495 → 492 ~ | 838 → 865 ~ | 20,351 → 23,291 ~ | 20,782 → 23,511 ~ |
| set aof always | 5,196 → 5,613 ~ | 7,945 → 7,906 ~ | 9,154 → 9,102 ~ | 14,887 → 10,201 ~ | 15,129 → 10,317 ~ | 15,129 → 10,317 ~ |
| set aof no d16 | 2,225 → 1,679 ~ | 3,441 → 2,814 ~ | 4,574 → 3,557 ~ | 17,885 → 22,357 ~ | 19,142 → 23,855 ~ | 19,142 → 23,855 ~ |
| set aof always d16 | 87,273 → 85,884 ~ | 123,272 → 122,546 ~ | 136,401 → 136,409 ~ | 136,401 → 136,592 ~ | 136,401 → 136,592 ~ | 136,401 → 136,592 ~ |
| set aof no 16KiB | 738 → 450 | 1,658 → 976 | 2,315 → 1,362 | 3,855 → 2,166 ~ | 19,844 → 3,889 ~ | 19,844 → 5,673 ~ |
| set aof everysec dedicated | 143 → 129 ~ | 258 → 223 ~ | 394 → 326 ~ | 1,050 → 590 ~ | 22,246 → 24,334 ~ | 22,324 → 24,479 ~ |

## What each feature costs

Throughput change relative to the same workload without the feature, using medians. `always` uses 200 keys instead of 10,000.

| Feature | Before | After |
| --- | ---: | ---: |
| Volatile GET, depth 16 | -6.5% | -23.5% |
| Volatile SET, depth 16 | -9.6% | -55.3% |
| Budget with LRU, GET, depth 16 | +2.7% | -16.7% |
| Budget with LRU, SET, depth 16 | +2.0% | -23.1% |
| Evicting LRU SET, depth 16 | -12.4% | -43.2% |
| Evicting LFU SET, depth 16 | -9.5% | -36.1% |
| Evicting volatile-ttl SET, depth 16 | -25.3% | -61.0% |
| AOF no, SET | -58.4% | -57.7% |
| AOF everysec, SET | -57.0% | -57.0% |
| AOF always, SET | -98.7% | -98.8% |
| AOF no, SET, depth 16 | -70.8% | -83.9% |
| Dedicated engine, GET | -31.8% | -36.5% |
| Dedicated engine, SET | -30.6% | -34.0% |
| Dedicated engine, GET, depth 16 | -48.3% | -70.8% |
| Dedicated engine, SET, depth 16 | -49.2% | -64.2% |

## Stages inside the server

Nanoseconds per operation on one thread, without a client. Each repetition takes the median of nine samples.

| Stage | Before ns | After ns | Ratio |
| --- | ---: | ---: | ---: |
| crc32 64 B | 297 | 87 | 0.32 [0.16, 0.42] |
| journal frame 64 B | 535 | 159 | 0.28 [0.20, 0.38] |
| crc32 1024 B | 2,486 | 644 | 0.26 [0.21, 0.29] |
| journal frame 1024 B | 3,284 | 801 | 0.26 [0.19, 0.29] |
| crc32 4096 B | 9,785 | 2,318 | 0.23 [0.20, 0.27] |
| journal frame 4096 B | 10,526 | 2,627 | 0.25 [0.20, 0.35] |
| crc32 65536 B | 155,573 | 45,667 | 0.29 [0.20, 0.39] |
| journal frame 65536 B | 232,559 | 67,527 | 0.28 [0.15, 0.35] |
| active cleanup 128 64 B | 52,099 | 53,051 | 1.01 [0.89, 1.15] ~ |
| get persistent 64 B | 389 | 433 | 1.12 [1.01, 1.25] ~ |
| set persistent 64 B | 475 | 477 | 1.00 [0.94, 1.42] ~ |
| get beside one volatile 64 B | 406 | 411 | 1.05 [0.85, 1.10] ~ |
| set beside one volatile 64 B | 513 | 522 | 1.02 [0.89, 1.15] ~ |
| get volatile 64 B | 514 | 535 | 1.03 [0.93, 1.33] ~ |
| set volatile 64 B | 1,059 | 982 | 0.94 [0.69, 0.98] ~ |
| get budget noeviction 64 B | 354 | 377 | 1.11 [0.83, 1.27] ~ |
| set budget noeviction 64 B | 491 | 492 | 0.99 [0.96, 1.45] ~ |
| get budget lru 64 B | 458 | 433 | 0.89 [0.81, 1.05] ~ |
| set budget lru 64 B | 580 | 544 | 0.95 [0.86, 1.07] ~ |
| get budget lfu 64 B | 457 | 467 | 1.03 [0.85, 1.09] ~ |
| set budget lfu 64 B | 585 | 632 | 1.09 [0.86, 1.38] ~ |
| set evicting lru 64 B | 858 | 795 | 0.93 [0.90, 1.02] ~ |
| set evicting lfu 64 B | 754 | 781 | 1.04 [0.85, 1.10] ~ |
| set evicting volatile ttl 64 B | 1,478 | 1,495 | 0.91 [0.90, 1.28] ~ |
| handoff mutex | 103 | 100 | 0.88 [0.82, 1.38] ~ |
| handoff dedicated | 1,518 | 1,438 | 0.88 [0.76, 1.22] ~ |
| socket mode pair | 679 | 654 | 0.96 [0.93, 1.00] ~ |
| socket send 70 B | 7,942 | 8,192 | 1.01 [0.92, 1.07] ~ |
| socket send 1120 B | 8,761 | 8,880 | 1.01 [1.00, 1.05] ~ |
| set journal no 64 B | 3,267 | 2,782 | 0.83 [0.63, 1.17] ~ |
| set journal no 4096 B | 20,255 | 11,531 | 0.57 [0.48, 0.66] |
| set journal no 65536 B | 233,717 | 94,569 | 0.40 [0.40, 0.43] |
| set journal always 64 B | 671,595 | 653,970 | 0.97 [0.71, 1.05] ~ |
| decode get 64 B | 299 | 256 | 0.90 [0.67, 0.93] ~ |
| decode set 64 B | 367 | 387 | 1.05 [0.91, 1.16] ~ |
| decode set 1024 B | 864 | 893 | 0.98 [0.90, 1.23] ~ |
| encode bulk 64 B | 44 | 44 | 0.98 [0.85, 1.14] ~ |
| encode bulk 1024 B | 75 | 82 | 0.98 [0.79, 1.09] ~ |
| encode bulk 16384 B | 2,610 | 3,747 | 1.34 [0.80, 1.63] ~ |
| wall clock | 33 | 32 | 0.97 [0.85, 1.50] ~ |
