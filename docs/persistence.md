# Persistence

FerrumDB can recover from a versioned append-only file (AOF). Enable it when starting the server.

~~~powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --appendfsync always --interactive
~~~

Use a new path for a fresh database. Restart with the same path to restore that database. Type `shutdown` in the server terminal to drain and close it. Persistence defaults to `--appendonly no`, which opens no file. With persistence enabled, the default target is `ferrumdb.aof` relative to the process working directory and the default sync policy is `always`. The path's parent directory must exist. `--aof-file`, `--appendfsync` and `--aof-recovery` require `--appendonly yes`. Keep files and backups in a private data directory.

## Execution and visibility

~~~mermaid
flowchart TD
    TCP[Decode RESP2 request] --> Gate[Acquire database mutex or dequeue on owner]
    Gate --> Check[Check journal size budget for the request]
    Check --> Exec[Validate and execute with command clock sample]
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

The existing store first applies changes to private in-memory state while the mutex guard or dedicated owner has exclusive access. An effect recorder collects bytes as those changes happen. The server appends the batch and completes any sync required by the selected policy before releasing the reply or allowing later commands to see the state. This design shares the existing command validation and execution path, keeps one time observation per operation, and avoids copying the database or re-evaluating the command. It uses fail-closed shutdown on journal errors instead of an undo log.

No network I/O runs inside the mutex or owner execution boundary. Synchronous file I/O adds latency to that boundary. Both client commands and scheduled expiration share the same serialization and journal ordering. An active cycle can stop below its normal removal budget to keep the journal batch within the format limit. Request preflight bounds both the number and serialized size of effects before the store changes. A request over budget receives a command error and leaves the journal healthy.

### Dataset budgets

Startup installs the logical budget after replay or snapshot restoration. Live recovered data remains available even above the configured limit. A rejected write produces no successful mutation record. Due keys reclaimed during admission are recorded in an independent AOF batch before any command effects. This preserves the command frame's capacity and the configured response durability. Evictions are Delete effects in the same frame as the write that caused them, so recovery applies both or neither. Deletions that exceed the frame limit go into earlier frames. [Eviction and recovery](eviction.md#persistence) SAVE validates an existing destination as a snapshot before creating its sidecar and repeats the check under lock. The active AOF and its empty lock file therefore fail SAVE's destination validation, including aliases. [Memory admission and recovery](memory-management.md)

## Version 1 binary format

All integers are unsigned little-endian. Every file starts with 12 bytes. The first ten are ASCII `FERRUMAOF` followed by a zero byte. The next two are the version, currently `01 00`.

| Frame field | Encoding |
| --- | --- |
| Payload size | Four bytes, from 9 through 67,108,864 |
| Payload | A four-byte positive effect count (up to 131,072), then exactly that many effects |
| Checksum | Four bytes of IEEE CRC-32 over the length prefix and payload. Computed eight bytes at a time since Phase 10A, with unchanged values |

Effects use a one-byte tag.

| Tag | Effect | Fields in order |
| ---: | --- | --- |
| 1 | Put | Key, value, deadline |
| 2 | Delete | Key |
| 3 | Set deadline | Key, deadline |

Each key or value is a four-byte byte length followed by exactly that many bytes, with a maximum of 16 MiB each. Empty buffers and arbitrary binary bytes are supported. The deadline is an eight-byte absolute Unix timestamp in milliseconds. Zero means persistent. CRC-32 detects accidental corruption and provides no authentication. FerrumDB uses its own binary AOF format. Redis AOF files cannot be used as FerrumDB journals.

## Startup and recovery

FerrumDB acquires a stable sibling lock and the journal's exclusive file lock before validation, then holds both through repair, appends and shutdown. A newly created file receives a header. Existing files require a complete valid header, including files of zero bytes. A second cooperating writer fails to start. File locks can be advisory and depend on the OS and filesystem. Keep the path stable and use one FerrumDB process per journal. [Rust file locking](https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock)

Strict is the default. It validates the header, format version, lengths, checksums and effect history in order and refuses startup on incomplete or corrupt records. Normal replay applies complete decoded batches and rebuilds the ordered index and storage accounting without running commands or checking intermediate deadlines. The last valid byte offset is the end of the last completely validated and replayed record.

Explicit `truncate-tail` permits a final partial length prefix, a valid declared length with incomplete payload, or a valid complete payload with missing checksum bytes. Available checksum bytes must match. Unsupported versions, malformed headers, invalid lengths, structurally invalid complete payloads and checksum-invalid complete records are fatal. Corruption in a complete interior record fails at that record. Recovery follows frame boundaries from the header. An incomplete payload lacks the checksum evidence needed to tell interrupted writes from damage that leaves a plausible final length.

~~~powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --aof-recovery truncate-tail --appendfsync everysec --interactive
~~~

Before truncation, FerrumDB copies the entire journal to a newly created sibling file and synchronizes it. The first name is `<journal>.tail-backup`. If it exists, FerrumDB tries suffixes `.1` through `.999`. Backup failure leaves the journal intact and refuses startup. After a successful backup, FerrumDB truncates at the last validated boundary, seeks there for appends, and synchronizes the repaired file regardless of policy. Truncation or sync failure refuses startup with the original bytes available in the backup. A successful repair discards only the incomplete final frame. Restart in strict mode to verify and continue with the repaired file. The backup may include values and keys and should receive the same access protections as the journal.

### Absolute deadlines on restart

After replaying the entire valid prefix, FerrumDB samples the wall clock once if the final state includes deadlines. This preserves later PERSIST and replacement operations. An unavailable clock aborts startup before repair or expiry writes. Startup appends actual deletions for all final due keys in bounded batches. It synchronizes the deletions before serving clients, including under `everysec` and `no`. Earlier wall time at a subsequent restart cannot restore a key removed by that durable deletion. A later replacement can recreate the key normally.

Recovery-generated frames and expirations have separate counters. A subsequent replay includes those frames in the normal history and emits no redundant deletion. Store event counters reset after recovery and the historical peak starts at the recovered dataset size. Wall time still governs outstanding deadlines. Forward jumps can cause earlier cleanup and backward jumps can delay it. Deletions lost in a crash before sync under a weaker policy may still be absent from the recovered journal.

## Synchronization and acknowledgement

| Policy | When an effectful command can reply | Between commands | Successful shutdown |
| --- | --- | --- | --- |
| Disabled | In-memory execution completed | Memory only | In-memory state is discarded |
| `always` | Full batch written and synced | Each batch already requested a sync | Final sync |
| `everysec` | Full batch write accepted by the OS | Sync dirty records on an approximately one-second schedule | Final sync |
| `no` | Full batch write accepted by the OS | OS writeback | Final sync |

The file owner flushes and calls `File::sync_all`. It writes directly through `File` without a user-space write buffer. The everysec deadline uses monotonic time independently of expiration wall time. Clean periodic ticks skip the file operation. The mutex engine reuses its maintenance thread. The dedicated owner checks deadlines even if its queue stays full. Sync keeps the same exclusive database access as journal appends, so a slow sync stalls commands. The next interval begins after the sync attempt, and missed ticks do not accumulate. Thread scheduling, time waiting for exclusive access and filesystem stalls can extend the window beyond one second.

A successful file sync asks the OS to persist file content and metadata. On Unix, FerrumDB also syncs the parent directory after it creates a journal, after it writes a tail backup and before it removes the tail, and after it publishes a snapshot or compacted journal. Without that step a power loss can remove a new file whose content was already synced. OS, filesystem and storage-device behavior can affect survival after a power loss. Process termination can leave OS cache pages intact. [Rust file synchronization](https://doc.rust-lang.org/std/fs/struct.File.html#method.sync_all)

## Failure boundaries

| Interruption | Recovery and acknowledgement |
| --- | --- |
| Before append | Tentative memory changes disappear with the process. Replay can recover only earlier recorded effects. |
| During append | Strict startup rejects an incomplete final frame. Explicit repair backs it up and retains the valid prefix. Complete detected corruption remains fatal. |
| Full append before sync | The record may survive and replay, or a crash may lose bytes or the whole suffix. `everysec` and `no` may have already acknowledged it. |
| Sync succeeds before reply arrives | The complete record is eligible for replay, subject to the filesystem guarantees. A disconnected client may see no reply even when the change survives. |
| After acknowledgement | `always` has requested sync for the batch. Weaker policies may still have dirty records. |
| During expiration cleanup | An active batch is written atomically like a command. Startup replays the prefix, then writes and syncs any extra deletions still due at its recovery clock sample. |
| During graceful shutdown | Accepted work drains. An in-flight maintenance operation can finish. A successful shutdown includes a final sync, and a failure is reported as a server error. |

Short writes and interrupted writes are handled by `write_all`. A terminal frame construction, write, flush or sync failure closes the execution gate and requests shutdown. The failing command receives a persistence error if its connection can still carry a reply. Queued commands cannot read or extend unsafe tentative state. Failed or lost replies can correspond to committed mutations. FerrumDB does not automatically retry them. An open, lock, backup, recovery validation, truncation or required recovery sync failure prevents serving any recovered state.

## INFO PERSISTENCE

| Field | Meaning |
| --- | --- |
| `aof_enabled` | 0 or 1 |
| `aof_current_size` | Active file bytes after recovery or replacement, plus accepted appends including a partial append on terminal failure |
| `aof_last_write_status` | `ok`, `err` on terminal failure, or `n/a` when disabled |
| `ferrumdb_aof_fsync_policy` | `always`, `everysec`, `no` or `disabled` |
| `ferrumdb_aof_records_written` | Complete frames appended this process, including startup deletes and complete frames before failed syncs. Image frames created by compaction or seeding are excluded. |
| `ferrumdb_aof_current_file_records` | Complete frames in the active journal. Updates to the new frame count at compaction. |
| `ferrumdb_aof_write_errors` | Frame construction or append failures |
| `ferrumdb_aof_sync_count` | Successful journal syncs, including applicable header, repair, seed, recovery and replacement-file syncs |
| `ferrumdb_aof_sync_errors` | Failed journal flushes or file syncs, including failed compaction staging syncs. A staging failure leaves the active writer usable. |
| `ferrumdb_aof_sync_micros_total` | Cumulative elapsed microseconds of journal flush and sync calls, including failures. Separate backup-file syncs are excluded. |
| `ferrumdb_aof_unsynced_records` | Complete frames written since the last successful sync. The header and partial writes are excluded. |
| `ferrumdb_aof_last_sync_status` | `ok` after a successful sync, `err` after failure or `n/a` before any journal sync |
| `ferrumdb_aof_replayed_records` | Complete frames applied from the existing file during startup |
| `ferrumdb_aof_replay_duration_us` | Monotonic microseconds spent validating and replaying the existing journal prefix. Excludes process startup, file lock acquisition, repair and startup expiration. |
| `ferrumdb_aof_repaired_bytes` | Physical bytes removed from the incomplete suffix at startup |
| `ferrumdb_aof_recovery_expirations` | Keys deleted and journaled during this startup |
| `ferrumdb_aof_recovery_records` | New frames containing those startup expirations |

INFO retains its section filtering and excludes journal and backup paths. Shutdown can make the failure counters unobservable to clients. These measurements describe FerrumDB's file operations. The journal grows with mutations until an explicit compaction.

## Database snapshots and AOF compaction

~~~powershell
cargo run --release -- --appendonly yes --aof-file target/demo.aof --snapshot-file target/demo.snap --appendfsync everysec --interactive
~~~

In a local client, run the following commands. SAVE requires a configured snapshot path. FERRUMDB.COMPACT requires append-only persistence. Each replies with `OK` after successful publication. Both are foreground operations. They hold the database execution boundary across serialization, file sync and publication. Client commands, active expiration and periodic AOF sync wait for that work. A long operation can exceed a client's socket timeout, even if it eventually publishes.

~~~text
SET example value
SAVE
FERRUMDB.COMPACT
INFO PERSISTENCE
~~~

### Snapshot format and recovery

The FerrumDB snapshot format stores a point-in-time image in its own binary format. Its 12-byte header is ASCII `FERRUMSNP`, a zero byte and version `01 00`. Unsigned numbers use little-endian byte order.

| Region | Bytes and contents |
| --- | --- |
| Header | 12 bytes |
| Zero or more frames | Four-byte payload length, payload, and a four-byte CRC-32 of the length and payload. The payload begins with a four-byte positive effect count followed by canonical Put effects. Each effect is tag 1, four-byte key length and key, four-byte value length and value, and an eight-byte absolute Unix millisecond deadline. Deadline zero represents a persistent key. |
| Required 16-byte footer | Four-byte zero sentinel, eight-byte key count and four-byte CRC-32 of those preceding 12 footer bytes. EOF must immediately follow the footer. |

Frames reuse the AOF v1 bounds. Key and value lengths are validated before allocation. Reading is streaming, with a bounded frame buffer and the reconstructed store in memory. The decoder rejects checksum failures, missing frames, duplicate keys, unexpected effect types, unsupported versions, trailing bytes and any missing or invalid footer. The key count must match the restored map. The format is specific to FerrumDB.

SAVE samples the clock once when deadlines exist, borrows live entries, and writes them without changing values, deadlines or accounting. Restoration validates the complete image into a private store, rebuilds the deadline index and accounting, and filters keys due at the recovery sample. Expiry retains the original absolute deadline. A required clock failure refuses the operation.

~~~powershell
cargo run --release -- --restore-snapshot target/demo.snap --interactive
cargo run --release -- --restore-snapshot target/demo.snap --appendonly yes --aof-file target/imported.aof --interactive
~~~

Ordinary AOF startup uses only the configured journal. A snapshot is loaded only with `--restore-snapshot`. When combined with AOF, the target journal must be absent. FerrumDB synchronizes a full version 1 journal and installs it with a same-directory hard link that fails if the destination already exists. Start subsequent servers with the seeded AOF path and no restore argument. This makes startup expiry in that imported history durable under every policy. A standalone snapshot stays immutable. Selecting an old snapshot again intentionally restores that historical image and reevaluates its deadlines at the new wall time. A backward clock may make an entry in that archived image live again if the archive still contains it.

### Journal replacement and writer locks

Compaction walks the same live state and writes it as canonical Put effects in version 1 AOF frames. It collects roughly 1 MiB per frame and places a larger legal Put into an independent frame. A deleted key or a key due at the captured timestamp has no Put. After publication, the owner removes the same due keys from memory using that timestamp, so later commands cannot write deadline changes for entries omitted from recovered history. The compacted file represents a single consistent cut even when its image spans several frames.

Both SAVE and compaction create an exclusive sibling temporary file, write a complete image, and flush and sync it before publication. They publish via same-directory rename. AOF compaction locks the replacement data file before rename and immediately assigns that open, end-positioned handle to the writer after rename. The old file stays open and locked until this switch. The configured journal path is the only startup authority, so recovery never scans temporary filenames.

The empty sibling file `<journal>.ferrumdb-lock` holds a stable exclusive OS lock for the server's lifetime. SAVE briefly locks the corresponding sidecar for its destination. Leave sidecars in place. Windows denies deletion and rename of the sidecar while its handle is open. On Unix, access to the data directory must prevent external unlink, rename or modification while a server runs. Operate on a single configured path per journal and avoid hard-link aliases. Stop older FerrumDB versions before upgrading. They can read the same v1 format, but homogeneous Phase 8C writers are required around replacement because older binaries do not take the sidecar lock.

Linux provides atomic destination replacement for a same-filesystem rename and keeps open handles attached to their original files. Rust maps Windows rename to native replacement APIs, subject to filesystem support and sharing modes. Windows 11 verification exercised publication with both AOF handles open and locked. Sharing or permission failures leave the prior file in place on supported local filesystems. FerrumDB uses no delete-first fallback. Files are synchronized before rename, and Unix also synchronizes the parent directory afterward. On Windows, namespace persistence across hardware power loss depends on the filesystem and OS. Use a local filesystem that supports same-directory replacement. If online compaction fails due to a filesystem limitation, take a snapshot, stop the server and restore it into a new AOF on a supported local volume. A fresh path preserves the old journal for recovery. [Linux rename semantics](https://man7.org/linux/man-pages/man2/rename.2.html) · [Linux directory sync](https://man7.org/linux/man-pages/man2/fsync.2.html) · [Rust rename platform behavior](https://doc.rust-lang.org/std/fs/fn.rename.html) · [Windows file sharing modes](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew)

| Interruption or error | Authoritative state |
| --- | --- |
| Before staging, during temporary creation or serialization, or before replacement sync | The current journal or prior snapshot remains authoritative. |
| After replacement sync and before rename | The previous path remains authoritative. A complete staging file can be left behind by a killed process. |
| At rename | On supported local filesystems the destination resolves to the old complete image or new complete image. |
| After rename, before switching handles | The new complete image is at the configured path. The execution gate stays held and both file identities are locked. |
| Before parent-directory sync completes | The new file is visible to process restart. Power-loss persistence depends on namespace durability. An AOF directory-sync failure closes execution and requires restart. A snapshot directory-sync failure reports that publication occurred with uncertain directory durability. |
| After publication or while returning a reply | The new image is authoritative and the writer uses its handle. A lost reply can conceal successful publication. |
| During later mutations | Normal `always`, `everysec` or `no` acknowledgement rules apply to appends on the replacement. |

A serialization, write, temporary-sync or rename error before publication preserves the old authority. The process removes temporary names it allocated when an operation returns an error. It intentionally leaves names from killed processes alone. They are unreferenced and can be inspected or removed after the server stops. Synchronous publication temporarily requires space for the old and new images. The tests inject failures at sync and rename, and kill isolated subprocesses immediately before and after the rename. These tests exercise process-crash behavior.

### Snapshot and compaction counters

| INFO field | Meaning |
| --- | --- |
| `ferrumdb_snapshot_count` | Successfully published SAVE operations in this process |
| `ferrumdb_snapshot_last_status` | Result of the last configured SAVE attempt. `n/a` before one has run. |
| `ferrumdb_snapshot_last_duration_ms` | Elapsed monotonic milliseconds for that attempt |
| `ferrumdb_snapshot_last_size_bytes` | Size of the last successfully published snapshot, or zero before success |
| `ferrumdb_snapshot_restore_duration_us` | Monotonic time to validate and restore the snapshot at startup. Excludes time seeding a new AOF. |
| `ferrumdb_aof_compaction_count` | Successfully completed compactions in this process |
| `ferrumdb_aof_compaction_last_status` | Result of the last configured compaction attempt |
| `ferrumdb_aof_compaction_last_duration_ms` | Elapsed monotonic milliseconds for that attempt |
| `ferrumdb_aof_compaction_before_bytes` | Journal size at the start of the most recent attempt |
| `ferrumdb_aof_compaction_after_bytes` | Journal size immediately after the most recent successful compaction |

### Phase 8C demonstration and measurements

~~~powershell
cargo build --release
python -B examples/compaction.py
python -B examples/compaction.py --measure
~~~

The demonstration creates 1,000 base keys on each engine, overwrites a fifth of them three times and deletes 100. It adds binary, empty and volatile values, checks the expected values and misses after restart, then appends and verifies a new value. Both engines recovered 903 live keys, returned `PTTL -2` for the key due during downtime, and restored the snapshot separately. The journals went from 255,323 bytes and 616 frames to 138,702 bytes and one frame, a 45.68% reduction.

Release trials ran on Windows 11 loopback, on an Intel Core i5-12450H, using `appendfsync no` and three trials per engine and size. Initial values were 128 bytes. The same fifth of each dataset was overwritten three times, and a tenth was deleted. The measured trials included one live absolute deadline but skipped the short-lived demonstration key. Reduction is `(before - after) / before × 100`.

| Engine | Base keys | Original AOF bytes | Compacted bytes | Reduction | Frames before → after | Snapshot bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| mutex | 1000 | 255258 | 138702 | 45.66% | 614 → 1 | 138718 |
| mutex | 5000 | 1275786 | 693102 | 45.67% | 3058 → 1 | 693118 |
| dedicated | 1000 | 255258 | 138702 | 45.66% | 614 → 1 | 138718 |
| dedicated | 5000 | 1275786 | 693102 | 45.67% | 3058 → 1 | 693118 |

| Engine | Base keys | SAVE RTT µs | Compact RTT µs | Replay before → after µs | Snapshot restore µs | Overlapping SAVE PING µs | Overlapping compaction PING µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| mutex | 1000 | 3759.60 | 3759.90 | 1111 → 846 | 938 | 3668.80 | 3642.20 |
| mutex | 5000 | 26319.70 | 7040.70 | 5697 → 3214 | 3378 | 26591.70 | 7137.60 |
| dedicated | 1000 | 3435.60 | 4193.50 | 1392 → 733 | 1027 | 3358.90 | 3896.20 |
| dedicated | 5000 | 27156.10 | 6359.70 | 5605 → 2874 | 3400 | 27085.30 | 6307.90 |

Each column is the median of three trials. The two PING columns use the highest PING RTT overlapping the corresponding operation in each trial on a second client. Replay and snapshot restore timings come from the server, excluding executable startup. The highest observed SAVE RTT was 123.0 ms for a dedicated 5,000-key trial, with an overlapping PING at 123.2 ms. These measurements show the foreground cost and reduced replay time for this overwrite-heavy workload. Size or replay improvements depend on how much obsolete history the input contains.

## Phase 8B demonstration and measurements

~~~powershell
cargo build --release
python -B examples/crash_recovery.py
python -B examples/crash_recovery.py --measure
~~~

The demonstration starts private loopback servers on both engines and kills only its own child processes. In the observed run both engines recovered six initial frames, intact binary bytes and both MSET values. The expired key returned `PTTL -2` and startup wrote one deletion frame. Strict startup exited with code 1 at offset 290 on the deliberately shortened checksum. Explicit repair replayed seven frames, removed 58 bytes, preserved a byte-for-byte 348-byte backup and left both keys from the incomplete batch absent.

The focused release run used Windows 11 loopback on an Intel Core i5-12450H, with the mutex engine, one client, a 128-byte value and ten warmup writes. Each policy ran three trials targeting 2.4 seconds. Actual windows ranged from 2.4000 to 2.4004 seconds. The table gives the median of each per-trial metric. Journal bytes include the header and warmup. Syncs and sync time are INFO deltas around the measured SET loop, which exclude warmup and final shutdown. Latency measures the client round trip. Faster policies produce more journal bytes in a fixed time window because they complete more writes.

| Policy | Seconds | SET/s | Mean µs | p50 µs | p95 µs | p99 µs | Journal bytes | Syncs | Total sync µs |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `disabled` | 2.4000 | 25790.51 | 38.57 | 32.60 | 66.90 | 103.50 | 0 | 0 | 0 |
| `always` | 2.4001 | 1987.20 | 502.65 | 449.50 | 680.30 | 895.90 | 774372 | 4770 | 1915263 |
| `everysec` | 2.4000 | 23702.04 | 42.00 | 35.60 | 69.10 | 110.00 | 9217002 | 2 | 41639 |
| `no` | 2.4000 | 24070.07 | 41.36 | 35.60 | 70.10 | 110.00 | 9360210 | 0 | 0 |

The periodic trials each crossed two sync cycles. Sync-on-ack paid for file sync in each measured round trip. Periodic sync and OS writeback acknowledged writes before this durability step. The numbers are specific to this workload, machine and filesystem.

## Phase 8A demonstration and measurements

The table below preserves the Phase 8A measurements. Run `cargo build --release` then `python -B examples/persistence.py` for graceful shutdown and restart on isolated mutex and dedicated servers. Use `python -B examples/persistence.py --measure` for the release probe. Each trial uses 250 sequential SET operations on the same key and payload after 10 warmup writes. Policies rotate across three trials per engine. Recorded latencies are loopback round-trip times.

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
