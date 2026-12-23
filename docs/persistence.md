# Append-only persistence

FerrumDB can recover from a versioned append-only file (AOF). Enable it when starting the server.

~~~powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --appendfsync always --interactive
~~~

Use a new path for a fresh database. Restart with the same path to restore that database. Type `shutdown` in the server terminal to drain and close it. Persistence defaults to `--appendonly no`, which opens no file. With persistence enabled, the default target is `ferrumdb.aof` relative to the process working directory and the default sync policy is `always`. The path's parent directory must exist. Both `--aof-file` and `--appendfsync` require `--appendonly yes`. Use a separate data directory or ignored `*.aof` paths for user data.

## Execution and visibility

~~~mermaid
flowchart TD
    TCP[Decode RESP2 request] --> Gate[Acquire database mutex or dequeue on owner]
    Gate --> Exec[Validate and execute with command clock sample]
    Exec --> Effects[Collect applied effects in a bounded frame]
    Effects --> Write[Append complete batch if state changed]
    Write --> Sync[Sync file when policy requires it]
    Sync --> Publish[Release state and return owned reply]
    Write -->|I/O failure| Stop[Suppress normal reply and begin shutdown]
    Sync -->|I/O failure| Stop
    Maintenance[Active expiration cycle under same gate] --> Effects
~~~

SET, MSET, conditional writes, arithmetic and APPEND record the resulting bytes and absolute deadline. TTL-only EXPIRE, PEXPIRE and PERSIST effects carry only the key and deadline. DEL and actual lazy, active and immediate deletions carry the key alone. A rejected or read-only command can still cause a real lazy deletion, which is recorded. A request that changes no stored data produces no record. The full set of effects from one command, including MSET, is framed as a single batch. The disabled mode skips effect collection.

The standalone library's `Store::clear` acts on its caller-owned in-memory store. The server has no command that invokes it.

The existing store first applies changes to private in-memory state while the mutex guard or dedicated owner has exclusive access. An effect recorder collects bytes as those changes happen. The server appends and synchronizes that batch before allowing any later command to see the state or releasing a successful reply. This design shares the existing command validation and execution path, keeps one time observation per operation, and avoids copying the database or re-evaluating the command. It uses fail-closed shutdown on journal errors instead of an undo log.

No network I/O runs inside the mutex or owner execution boundary. Synchronous file I/O adds latency to that boundary. Both client commands and scheduled expiration share the same serialization and journal ordering. An active cycle can stop below its normal removal budget to keep the journal batch within the format limit.

## Version 1 binary format

All integers are unsigned little-endian. Every file starts with 12 bytes. The first ten are ASCII `FERRUMAOF` followed by a zero byte. The next two are the version, currently `01 00`.

| Frame field | Encoding |
| --- | --- |
| Payload size | Four bytes, from 9 through 67,108,864 |
| Payload | A four-byte positive effect count (up to 131,072), then exactly that many effects |
| Checksum | Four bytes of IEEE CRC-32 over the length prefix and payload |

Effects use a one-byte tag.

| Tag | Effect | Fields in order |
| ---: | --- | --- |
| 1 | Put | Key, value, deadline |
| 2 | Delete | Key |
| 3 | Set deadline | Key, deadline |

Each key or value is a four-byte byte length followed by exactly that many bytes, with a maximum of 16 MiB each. Empty buffers and arbitrary binary bytes are supported. The deadline is an eight-byte absolute Unix timestamp in milliseconds. Zero means persistent. CRC-32 detects accidental corruption and provides no authentication. FerrumDB uses its own binary AOF format. Redis AOF files cannot be used as FerrumDB journals.

## Startup and recovery

~~~mermaid
flowchart LR
    Open[Open file and take exclusive writer lock] --> Frames[Validate header and complete frames in order]
    Frames --> Replay[Apply binary effects and rebuild index]
    Replay --> Cut[Sample wall time once and remove due final entries]
    Cut --> Serve[Start listeners and maintenance]
    Frames -->|Invalid or incomplete record| Refuse[Fail startup without altering the file]
    Cut -->|Required time unavailable| Refuse
~~~

Startup opens the file once. An absent or empty file receives a header. Existing nonempty data must pass header, version, framing, bound and checksum validation. Record lengths are checked against both the format limits and the remaining file size before allocating a payload buffer. A corrupt, unsupported or truncated file aborts startup. Phase 8A has strict recovery, so it does not truncate or recover a valid prefix automatically.

Replay applies only complete decoded batches and skips command parsing, conditional tests and clock-based expiry. It rebuilds the ordered index and primary memory accounting as it applies effects. Only after all batches are applied does recovery evaluate final deadlines. This preserves a later PERSIST or replacement whose earlier deadline is already in the past. A volatile key loses elapsed TTL during downtime. If the recovered state includes deadlines and the clock cannot be read, startup fails. Replaying and filtering write no extra records. Store event counters reset at startup, and the historical peak starts at the recovered dataset byte count. The separate AOF replay counter reports complete frames read.

A backward wall-clock change can delay expiration. If a previous startup discarded a due key based solely on its recovery-time sample, a subsequent restart after a backward clock adjustment can recover it from the original journal. Logged lazy, active and immediate deletions are replayed in order regardless of clock movement.

## File locking, synchronization and failures

FerrumDB holds a safe standard-library exclusive file lock from startup through shutdown. A second cooperating writer fails at open. On platforms with advisory locks, an external writer can disregard the lock. Keep the file under one FerrumDB process, and keep its path stable while the server runs. [Rust file locking](https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock)

| Policy | Successful reply | Graceful shutdown |
| --- | --- | --- |
| Disabled | In-memory command completion | In-memory state is discarded |
| `always` | Full record write plus successful `File::sync_all` for each recorded batch | Synchronizes the open file before closing |
| `no` | Full record write accepted by the OS | Synchronizes the open file before closing |

The writer uses a single file handle, with no user-space write buffer. It retries interrupted writes and propagates failures after short writes through `write_all`. The OS can retain dirty pages after a write. Under `no`, a crash or power failure can lose recent acknowledged writes. File synchronization asks the OS to write file content and metadata. FerrumDB does not separately synchronize the parent directory entry, and filesystem and device behavior can limit power-loss protection. [Rust file synchronization](https://doc.rust-lang.org/std/fs/struct.File.html#method.sync_all)

A codec, append or sync failure marks the journal terminal and begins shutdown. The failing command returns a persistence error when its reply can be delivered. Later admitted requests cannot read or mutate the tentative state. A complete record can survive an unsuccessful sync or a lost reply and be applied on restart. The client cannot infer the mutation outcome from such a failure. FerrumDB does not retry it. A partial record causes strict recovery to reject the file. Graceful shutdown reports a failed final sync as an error.

## INFO PERSISTENCE

| Field | Meaning |
| --- | --- |
| `aof_enabled` | 0 or 1 |
| `aof_current_size` | Bytes at startup plus bytes accepted by successful OS write calls |
| `aof_last_write_status` | `ok`, `err` on terminal failure, or `n/a` when disabled. Shutdown can close connections before the failure state is observable. |
| `ferrumdb_aof_records_written` | Complete frames appended during this process, including a complete append followed by a failed sync |
| `ferrumdb_aof_write_errors` | Frame construction or append failures |
| `ferrumdb_aof_sync_errors` | File synchronization failures |
| `ferrumdb_aof_replayed_records` | Complete frames applied at startup |
| `ferrumdb_aof_fsync_policy` | `always`, `no`, or `disabled` |

INFO filters, aliases and RESP2 formatting include this section. INFO does not disclose the journal path. Snapshots, compaction, automatic tail repair, and the every-second sync policy are outside Phase 8A. Without compaction the journal grows with mutations, and startup replay time grows with the file.

## Demonstration and measurements

Run `cargo build --release` then `python -B examples/persistence.py` for graceful shutdown and restart on isolated mutex and dedicated servers. Use `python -B examples/persistence.py --measure` for the release probe. Each trial uses 250 sequential SET operations on the same key and payload after 10 warmup writes. Policies rotate across three trials per engine. Recorded latencies are loopback round-trip times.

Both engines wrote nine frames into a 345-byte journal, and replayed all nine without growing the file. The demo recovered `Sarthak`, counter `3`, binary bytes `00 0d 0a ff`, and the persistent value `keep`. The deleted key remained absent. The recorded PTTL changed from 59,998 to 59,949 ms on mutex and 59,999 to 59,959 ms on dedicated across graceful restarts.

| Engine | Sync policy | Median SET/s | p50 µs | p95 µs | p99 µs | Journal growth per trial |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| mutex | disabled | 18275.66 | 43.70 | 112.00 | 164.50 | 0 |
| mutex | no | 14576.15 | 48.10 | 132.30 | 169.30 | 40500 |
| mutex | always | 1755.32 | 506.10 | 855.00 | 1364.80 | 40500 |
| dedicated | disabled | 11727.78 | 76.50 | 146.40 | 180.70 | 0 |
| dedicated | no | 10449.98 | 76.80 | 171.10 | 197.50 | 40500 |
| dedicated | always | 1033.60 | 559.80 | 1142.00 | 21333.80 | 40500 |

These are medians from three Windows loopback trials per setting. Sync-on-ack and deferred writeback offer different durability guarantees. The tail measurements vary with the OS, drive and scheduling, and include the TCP client round trip.
