# Tail latency and worker progress

Latency is in µs. Every percentile pools all client samples within one run. Tables show the median of those run statistics. Counts are summed across repetitions. The minimum run population determines how well each extreme rank is supported. A dagger flags fewer than 100,000 samples in at least one run, giving fewer than ten observations beyond the nominal p99.99 rank. Below 10,000, p99.99 is the maximum.

[Run distributions and threshold counts](runs.csv) · [Workers](workers.csv) · [Lock summaries](lock_summary.csv) · [Arrival examples](arrivals.csv)

![p99 latency by concurrency](p99.svg)

![p99.9 latency by concurrency](p999.svg)

![p99.99 latency by concurrency](p9999.svg)

![Completed operations by worker · fairness](fairness.svg)

![GET worker throughput distribution](workers.svg)

![GET requests exceeding the threshold](exceedances.svg)

![GET lock wait distribution](waits.svg)

![Effect of lock tracing on GET p99.99](trace.svg)

![Effect of server TCP_NODELAY on GET p99.99](nodelay.svg)

## Closed loop

| Workload | Clients | Server | Samples | Min run | Commands/s | p50 | p90 | p95 | p99 | p99.9 | p99.99 | Worst | Jain |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ping | 1 | plain | 304,778 | 79,511† | 36,201 | 24.5 | 32.2 | 43.9 | 78.0 | 143.8 | 283.3 | 5,125.2 | 1.00000 |
| get | 1 | plain | 292,416 | 84,187† | 34,435 | 24.8 | 35.6 | 55.3 | 102.0 | 160.6 | 391.3 | 5,424.9 | 1.00000 |
| shared | 1 | plain | 308,774 | 93,264† | 32,231 | 24.3 | 47.3 | 64.5 | 104.1 | 165.5 | 296.6 | 1,229.9 | 1.00000 |
| independent | 1 | plain | 329,539 | 98,433† | 38,248 | 24.0 | 28.1 | 36.8 | 79.8 | 141.1 | 249.6 | 3,482.0 | 1.00000 |
| ping | 4 | plain | 723,932 | 197,460 | 75,956 | 50.8 | 70.4 | 76.6 | 93.1 | 145.5 | 360.2 | 4,099.2 | 0.99990 |
| get | 4 | plain | 722,571 | 196,663 | 80,664 | 47.7 | 65.7 | 71.0 | 82.3 | 114.2 | 276.0 | 2,242.4 | 0.99983 |
| shared | 4 | plain | 741,302 | 215,435 | 81,965 | 46.6 | 64.7 | 70.0 | 81.2 | 123.4 | 233.3 | 4,043.4 | 0.99981 |
| independent | 4 | plain | 747,316 | 223,419 | 78,872 | 48.8 | 67.2 | 73.0 | 86.7 | 128.1 | 213.2 | 4,995.7 | 0.99997 |
| ping | 8 | plain | 1,154,984 | 363,488 | 124,144 | 59.4 | 81.3 | 93.5 | 111.8 | 153.5 | 1,131.1 | 20,397.8 | 0.96978 |
| get | 8 | plain | 1,112,936 | 340,497 | 121,104 | 60.5 | 81.8 | 86.9 | 104.2 | 140.0 | 374.2 | 10,622.4 | 0.99206 |
| get | 8 | trace | 1,093,000 | 336,170 | 119,316 | 61.1 | 86.1 | 92.6 | 111.9 | 186.2 | 1,387.2 | 17,539.7 | 0.98218 |
| get | 8 | nodelay | 1,080,739 | 320,511 | 121,708 | 60.8 | 82.5 | 88.9 | 105.0 | 150.9 | 2,360.6 | 16,089.5 | 0.98976 |
| shared | 8 | plain | 1,122,429 | 359,015 | 124,006 | 57.1 | 86.6 | 99.1 | 124.3 | 179.3 | 1,470.5 | 18,494.1 | 0.97996 |
| independent | 8 | plain | 1,141,497 | 364,667 | 122,524 | 59.7 | 82.3 | 89.0 | 109.8 | 144.0 | 278.1 | 8,552.9 | 0.98198 |
| ping | 12 | plain | 1,364,362 | 435,332 | 149,737 | 67.2 | 104.2 | 116.2 | 209.8 | 1,308.1 | 5,291.4 | 28,309.2 | 0.93073 |
| get | 12 | plain | 1,387,863 | 447,599 | 152,036 | 66.2 | 104.8 | 116.6 | 187.2 | 986.0 | 4,907.0 | 29,720.6 | 0.94298 |
| shared | 12 | plain | 1,369,150 | 426,250 | 151,031 | 63.8 | 104.6 | 116.9 | 205.1 | 1,048.2 | 3,813.4 | 36,372.6 | 0.94005 |
| independent | 12 | plain | 1,391,238 | 451,834 | 153,898 | 64.8 | 104.5 | 117.0 | 183.7 | 1,075.7 | 5,992.0 | 33,984.6 | 0.94783 |
| ping | 16 | plain | 1,410,455 | 464,039 | 155,921 | 65.8 | 106.7 | 128.4 | 282.8 | 6,842.7 | 25,222.7 | 74,260.4 | 0.85192 |
| get | 16 | plain | 1,396,796 | 448,245 | 154,813 | 69.4 | 112.7 | 139.2 | 256.1 | 5,514.1 | 25,450.8 | 75,258.3 | 0.88432 |
| shared | 16 | plain | 1,413,497 | 456,941 | 154,610 | 68.1 | 109.3 | 134.9 | 300.7 | 6,503.1 | 23,591.8 | 69,894.4 | 0.90454 |
| independent | 16 | plain | 1,434,167 | 468,744 | 156,408 | 68.0 | 108.8 | 135.6 | 345.1 | 5,975.1 | 17,630.7 | 67,482.4 | 0.89817 |
| ping | 32 | plain | 1,447,753 | 474,163 | 158,421 | 75.2 | 117.9 | 140.0 | 428.1 | 36,191.2 | 62,232.4 | 362,853.8 | 0.96368 |
| get | 32 | plain | 1,405,305 | 454,204 | 155,112 | 87.0 | 136.5 | 157.8 | 472.1 | 33,099.2 | 65,614.3 | 275,736.3 | 0.96365 |
| get | 32 | trace | 1,397,644 | 460,324 | 154,692 | 86.9 | 136.4 | 163.0 | 706.5 | 31,296.5 | 58,338.1 | 270,411.8 | 0.96485 |
| get | 32 | nodelay | 1,388,205 | 459,186 | 154,010 | 81.9 | 133.6 | 160.7 | 548.1 | 34,693.9 | 58,463.7 | 251,910.6 | 0.96537 |
| shared | 32 | plain | 1,413,952 | 466,465 | 155,820 | 86.4 | 137.1 | 162.6 | 877.2 | 29,032.1 | 54,224.4 | 220,692.7 | 0.96542 |
| independent | 32 | plain | 1,418,856 | 467,225 | 156,430 | 82.7 | 130.8 | 157.9 | 684.2 | 30,269.0 | 57,437.5 | 291,293.9 | 0.96811 |
| ping | 64 | plain | 1,391,425 | 458,872 | 154,469 | 86.8 | 141.0 | 180.8 | 431.4 | 112,187.4 | 200,726.8 | 529,064.6 | 0.90809 |
| get | 64 | plain | 2,737,837 | 908,580 | 151,862 | 90.9 | 147.5 | 184.1 | 561.8 | 107,736.5 | 200,848.1 | 1,265,230.6 | 0.90454 |
| get | 64 | trace | 2,704,158 | 890,057 | 149,715 | 94.7 | 146.9 | 177.2 | 588.7 | 94,829.6 | 206,809.9 | 835,170.9 | 0.92966 |
| get | 64 | nodelay | 2,715,341 | 890,236 | 151,773 | 90.3 | 139.9 | 170.9 | 576.6 | 103,752.9 | 199,646.0 | 806,706.4 | 0.91629 |
| shared | 64 | plain | 1,378,124 | 451,090 | 153,929 | 93.3 | 153.0 | 185.5 | 655.6 | 94,374.0 | 185,374.0 | 532,301.6 | 0.90537 |
| independent | 64 | plain | 1,371,406 | 450,093 | 153,280 | 95.7 | 158.4 | 197.5 | 589.7 | 90,830.0 | 194,352.1 | 607,883.3 | 0.89894 |

## Fixed arrivals · eight GET workers

| Offered/s | Delivered/s | Completions | Dropped | p99 dispatch lag µs | p99 sent to reply µs | p99 scheduled to reply µs |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 25,000 | 24,957 | 224,347 | 653 | 9.2 | 93.3 | 98.4 |
| 50,000 | 49,877 | 447,780 | 2,220 | 15.3 | 97.9 | 107.3 |
| 100,000 | 99,468 | 877,216 | 22,784 | 51.7 | 105.5 | 136.5 |

## GET progress and CPU

Rates are medians of run-level worker statistics. Gap includes the first dispatch and the drain. CPU uses core equivalents, excluding missing or overlong samples. Thread counts include sleeping threads. See [worker records](workers.csv).

| Clients | Min/s | Median/s | Max/s | CV | Largest gap µs | Server/client threads | CPU pairs | Server/client cores |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 34,435 | 34,435 | 34,435 | 0.000 | 5,425.1 | 6 / 6 | 3 | 0.50 / 0.58 |
| 4 | 19,756 | 20,254 | 20,401 | 0.013 | 2,242.4 | 9 / 9 | 3 | 2.42 / 2.35 |
| 8 | 14,361 | 15,710 | 15,941 | 0.089 | 10,622.4 | 13 / 13 | 1 | 4.41 / 4.27 |
| 12 | 8,822 | 13,795 | 15,580 | 0.246 | 29,720.7 | 16 / 17 | 0 | — |
| 16 | 5,559 | 7,999 | 14,232 | 0.362 | 75,784.1 | 21 / 21 | 0 | — |
| 32 | 2,892 | 4,988 | 6,207 | 0.194 | 297,251.9 | 37 / 37 | 0 | — |
| 64 | 1,122 | 2,082 | 3,822 | 0.325 | 1,265,805.3 | 69 / 69 | 0 | — |

## Same-request GET examples

The largest retained client latency in each traced run. Sequence starts at one after warmup. Residual is client latency less both server intervals for this same request. All durations are µs. [Event data](events.csv)

| Clients | Run | Worker | Seq | Client | Wait | Hold | Residual |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 8 | 11 | 0 | 16302 | 578.2 | 472.2 | 2.3 | 103.7 |
| 32 | 25 | 29 | 12380 | 270,411.8 | 270,310.1 | 0.8 | 100.9 |
| 64 | 31 | 11 | 1279 | 835,170.9 | 725,010.7 | 1.9 | 110,158.3 |
| 8 | 47 | 7 | 26102 | 1,014.7 | 0.1 | 294.5 | 720.1 |
| 32 | 61 | 9 | 11075 | 143,875.0 | 100,919.6 | 30.7 | 42,924.7 |
| 64 | 67 | 56 | 9179 | 462,061.1 | 461,772.6 | 0.9 | 287.6 |
| 8 | 86 | 3 | 8348 | 370.6 | 0.2 | 305.7 | 64.7 |
| 32 | 100 | 30 | 11533 | 107,606.0 | 107,541.0 | 1.2 | 63.8 |
| 64 | 106 | 30 | 12421 | 522,082.5 | 480,205.6 | 1.5 | 41,875.4 |

## GET controls

Change uses the ratio of run medians against the plain server. Same number of clients and identical load configuration in both arms. No significance test is implied.

| Clients | Variant | Replies | Rate change | p99 µs | p99.9 µs | p99.99 µs |
| ---: | --- | ---: | ---: | ---: | ---: | ---: |
| 8 | trace | 1,093,000 | -1.48% | 111.9 | 186.2 | 1,387.2 |
| 8 | nodelay | 1,080,739 | +0.50% | 105.0 | 150.9 | 2,360.6 |
| 32 | trace | 1,397,644 | -0.27% | 706.5 | 31,296.5 | 58,338.1 |
| 32 | nodelay | 1,388,205 | -0.71% | 548.1 | 34,693.9 | 58,463.7 |
| 64 | trace | 2,704,158 | -1.41% | 588.7 | 94,829.6 | 206,809.9 |
| 64 | nodelay | 2,715,341 | -0.06% | 576.6 | 103,752.9 | 199,646.0 |
