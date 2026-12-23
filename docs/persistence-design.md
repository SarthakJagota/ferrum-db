# Persistence integration design

Both execution engines capture canonical effects and append them in database order. The same execution boundary now protects streamed snapshots and synchronous compaction. [Persistence implementation and verification](persistence.md)

## Capture applied effects

The mutex engine holds the store lock through each command. The dedicated engine executes commands and active batches on the queue owner. Each engine keeps exclusive database access from effect collection through append and any sync required before acknowledgement. A successful network write can still lose its reply, so socket I/O belongs outside the durability decision.

| Path | Durable effect to capture |
| --- | --- |
| SET, MSET, APPEND, INCR and their variants | Value change and the resulting absolute deadline or persistent state. Keep the entire applied MSET in one atomic record. |
| EXPIRE and PEXPIRE | A successful change stores the resolved absolute deadline. Capture any earlier lazy removal separately from an immediate removal caused by the applied command. |
| PERSIST | A successful change clears the stored deadline and leaves the value intact. |
| DEL and immediate expiration | Record deletion when an actual stored entry was removed. A past-deadline SET on an absent key has no resulting durable value. |
| Lazy expiration on any command | Record the actual deletion, including when a read or rejected conditional write triggered it. |
| Active expiration | Record the removals performed by each committed batch in their observed order. Failed clock samples and no-op cycles produce no data changes. |

Persist the result of conditions and arithmetic. Evaluating NX, XX, GT, LT or INCR again during replay can produce a different result. Keep command and maintenance events in the same mutation order, including an expiration followed by recreation of the same binary key. Counters describe a running process. They can start fresh on recovery.

## Store absolute deadlines

Each entry holds an optional absolute Unix millisecond deadline. Resolve relative EX and PX operands on initial execution, then persist the resolved deadline with the applied mutation. EXAT, PXAT, EXPIRE and PEXPIRE converge on that same representation. A replacement that clears or retains a deadline records the resulting state explicitly.

Replay restores the final value and deadline for each key before reading the clock. Checking intermediate deadlines would drop records needed by later PERSIST or replacement effects. A future snapshot must capture values and deadlines at a consistent journal boundary so this ordering also holds when replay starts from a snapshot.

The existing `write_entry` and `DeadlineIndex::replace` paths maintain key and payload accounting and the deadline index together. `remove_indexed_entry` coordinates removal. The recovery operation reuses these primitives with supplied absolute deadlines and skips clock-dependent condition checks during replay. Existing client handlers sample time and check conditions, so they do not serve as replay APIs. Rebuild the index from recovered records. The index is derived state. If recovery cannot read a trustworthy clock, report the failure before serving the rebuilt database.

## Record limits and failure isolation

The 64 MiB payload limit includes the four-byte effect count. The largest current multi-key mutation is MSET. For each pair with key length K and value length V, a lazy deletion plus replacement takes at most `22 + 2K + V` bytes. Two legal RESP bulk arguments take at least `12 + K + V` bytes, so the total effect payload fits under twice the 32 MiB maximum request size, including the count. DEL, EXISTS and MGET can log at most one delete per supplied key. A single-key operation can emit at most a lazy delete and a new value or deadline, including a maximum-sized APPEND result. The maximum effect count accommodates these cases. Preflight also rejects larger in-process frames and protects against changing the protocol limits independently of the journal capacity. A future multi-key command must participate in this calculation.

The state gate owns the store, effect buffer and locked file. Commands change the private store and collect effects under the same gate. Once a write or sync fails the gate returns an AOF error before any later execution and asks the listener to drain. This keeps unrecorded changes private without a per-command undo log. Read or allocation failures while replaying keep partially rebuilt state private. The decoder and replay buffers use fallible reservation where practical. The standard library deadline tree still allocates through its ordinary insertion path.

## Time domains and ownership

The wall clock determines expiration. The independent periodic sync timer uses `Instant` and schedules from completion of its previous attempt. The mutex maintainer waits on the lifecycle condition variable and acquires the same database lock as client workers only when a tick requires it. The dedicated owner waits for the earlier of the next expiration or sync tick and checks timing after each dequeued message. Neither engine delegates writes or syncs to another file owner. The listener joins connection workers before dropping the database. Mutex maintenance has already been signalled to stop, and a dedicated shutdown marker is sent after the last connection worker exits. The final file sync runs while the file is still locked.

After valid-prefix replay the clock is sampled before a potential repair. A private startup store uses the usual expiration path to collect bounded delete batches. Sync of these frames is required before serving. If startup fails mid-cleanup, a later replay can see complete deletion frames already written and still has to handle any incomplete final frame under the configured policy. A startup that completed the sync cannot later restore those deleted entries just because its wall time moved backward.

## State images and replacement

The store yields borrowed key, value and absolute deadline tuples at a caller-supplied cutoff. A writer consumes this iterator inside the same exclusive execution boundary that protects appends. It groups canonical Puts into bounded frames and never collects the full image into another map or byte buffer. After compaction publishes, the owner removes keys due at the same cutoff from memory. Applying this removal before publication could discard a key on an unsuccessful compaction. Applying it after releasing the gate could let a backward clock expose a key absent from the compacted file.

Snapshots reuse the Put frame codec with independent magic and a required footer. The loader rejects duplicates before inserting a key and invokes the existing accounting and deadline index update path. Ordinary replay still allows later puts to replace earlier entries. No journal offset or checkpoint from an arbitrary AOF is used with a snapshot. A new seeded AOF is an explicit, synchronized starting history.

The configured filename acts as the publication pointer, so there is no manifest or generation selection. A staging file is fully encoded and synchronized beside its destination. For compaction, both the previous data handle and replacement handle are locked before rename, and the stable sidecar spans the entire operation. The pre-opened writer already sits at the replacement's end and transfers directly into the live AOF. A pre-rename failure leaves the active writer intact. A failure after switching handles can never send subsequent appends to the obsolete file. Unix syncs the parent directory after publication. Windows file sharing and replacement support are filesystem-dependent. [Platform behavior and crash cases](persistence.md#journal-replacement-and-writer-locks)

## Verification design

- The writer trait makes short, zero-length and interrupted writes deterministic. Injected errors distinguish a failed append after some accepted bytes from a flush or sync error after a complete record. The counters track this distinction and retries stay blocked.
- The repair seam injects backup and truncate failures. Separate byte fixtures exercise header and length rejection, CRC failures at the tail and interior, and all incomplete frame boundaries. A partial batch never reaches storage.
- Manual clock tests replay PERSIST, replacement and a due key before restarting again with an earlier timestamp. They check that the delete was synced even with deferred policies and that a second startup writes no duplicate delete.
- Subprocess tests kill only the child they start and restart under the same journal path. Exact assertions cover sync-on-ack and repaired prefixes. Weaker-policy assertions verify an ordered prefix and atomicity. An OS process kill leaves the filesystem and storage stack running, so hardware power-loss behavior remains untested.
- Both engines run concurrent commands with persistence. Capacity-one dedicated tests exercise queue pressure, periodic sync progress and a failed periodic sync while traffic is in flight.
- Snapshot and compaction tests use deterministic write, sync and replacement failures and stop private subprocesses at file-publication barriers. TCP integration tests verify both engines, including concurrent writes around compaction, append after publication, explicit snapshot import, and graceful shutdown.

See the file format, backup and crash boundaries in the persistence guide. [Append-only persistence](persistence.md)
