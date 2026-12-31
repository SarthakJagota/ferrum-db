# FerrumDB documentation

One page per topic. Start with commands and deployment to use the server, or with concurrency and storage to understand it.

## Using it

| Page | Contents |
| --- | --- |
| [Commands](commands.md) | Every command, its options, exact replies and size limits |
| [Compatibility](compatibility.md) | Differences from Redis and how they were tested |
| [Deployment](deployment.md) | Installation, configurations, Docker and CI |
| [Server lifecycle](server-lifecycle.md) | Connection limits, timeouts, signals and shutdown |

## How it works

| Page | Contents |
| --- | --- |
| [RESP2 protocol](protocol.md) | Encoder, decoders, limits and pipelining |
| [Storage architecture](storage.md) | Records, indexes, accounting and the Rust library |
| [Concurrency](concurrency.md) | Who owns what, and the path of a request |
| [Execution engines](execution-engines.md) | Mutex and dedicated owner compared |
| [Expiration](expiration.md) | Deadlines, access checks and background cleanup |
| [Persistence](persistence.md) | Journal, snapshots, recovery and guarantees |
| [Persistence integration](persistence-design.md) | How changes reach the journal |
| [Memory management](memory-management.md) | What the budget counts and when writes are refused |
| [Eviction](eviction.md) | The four policies, their cost and Redis differences |

## Benchmarks

All recorded measurements come from one laptop and are kept as published. Each page explains its method and limits.

| Page | Question |
| --- | --- |
| [Comparison with Redis](reliability.md#comparison-with-redis) | Matched runs against Redis 8.12.2 |
| [Final optimization](performance.md) | What grouping replies and faster checksums gained |
| [Network](network-benchmarks.md) | Throughput and latency over loopback |
| [Tail latency](tail-latency.md) | Where rare slow requests come from |
| [Storage](benchmarks.md) | Cost of single operations without a network |

The data is in [benchmarks/results](../benchmarks/results).

## Project

| Page | Contents |
| --- | --- |
| [Testing](testing.md) | How to run every check |
| [Reliability report](reliability.md) | Results, defects found, audit and remaining limits |
| [Release report](release-report.md) | Facts for the first release |
| [Releasing](releasing.md) | Steps to build and publish a release |
| [Development status](development-status.md) | History by phase |
| [Design record](architecture.md) | Older decisions in detail |
