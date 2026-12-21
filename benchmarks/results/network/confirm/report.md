# FerrumDB network measurements

Each row reports medians across runs. Brackets give the observed throughput range. Latency is in microseconds per complete batch. Depth one measures a single command. All measurements passed validation. The [raw results](raw.csv) include each run's extrema and counts.

## Default server

| Workload | Clients | Bytes | Keys | Depth | Commands/run | Commands/s [low, high] | Mean µs | p50 µs | p95 µs | p99 µs | MiB/s | Key ops/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| shared | 8 | 0 | 1 | 1 | 192000 | 130,283 [117,607, 133,117] | 56.35 | 52.70 | 82.40 | 103.60 | 0.00 | 130,283 |
| shared | 8 | 0 | 1 | 4 | 256000 | 163,761 [144,037, 187,844] | 152.56 | 134.50 | 229.80 | 256.70 | 0.00 | 163,761 |
| shared | 8 | 0 | 1 | 16 | 320000 | 197,560 [156,258, 246,739] | 502.46 | 426.60 | 643.00 | 751.10 | 0.00 | 197,560 |
| shared | 8 | 0 | 1 | 64 | 320000 | 199,864 [158,871, 256,011] | 1,884.92 | 1,561.90 | 2,439.00 | 2,986.80 | 0.00 | 199,864 |
