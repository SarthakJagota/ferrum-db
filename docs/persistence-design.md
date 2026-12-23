# Persistence integration design

The Phase 7E design is implemented for strict append-only recovery in Phase 8A. The server records effects within the existing storage boundaries and releases replies after the configured durability step. Snapshots remain a design extension. [Current AOF implementation and verification](persistence.md)

## Capture applied effects

The mutex engine holds the store lock through each command. The dedicated engine executes commands and active batches on the queue owner. These are the ordering points for any future journal. Prepare and order effects while holding exclusive database access. A successful network write can still lose its reply, so socket I/O belongs outside the durability decision.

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

A snapshot should capture physical records and their deadlines at a consistent sequence boundary. Record the journal sequence corresponding to that cut. On recovery, load the snapshot, apply later committed effects in order, then take a trusted wall-clock sample and discard still-volatile records due at that sample. Start request processing and scheduled maintenance after reconstruction. Filtering intermediate journal states against recovery time could drop a value before a later PERSIST or deadline replacement reestablishes its lifetime.

The existing `write_entry` and `DeadlineIndex::replace` paths maintain key and payload accounting and the deadline index together. `remove_indexed_entry` coordinates removal. The recovery operation reuses these primitives with supplied absolute deadlines and skips clock-dependent condition checks during replay. Existing client handlers sample time and check conditions, so they do not serve as replay APIs. Rebuild the index from recovered records. The index is derived state. If recovery cannot read a trustworthy clock, report the failure before serving the rebuilt database.

## Phase 8A verification cases

- Replay a relative TTL after downtime and verify that remaining lifetime reflects the original deadline.
- Replay timed writes followed by PERSIST, replacement, explicit deletion, and recreation.
- Reject startup for a truncated final journal record without exposing a partial MSET.
- Merge a snapshot cut with later lazy and active removals and confirm physical keys, index entries and reported buffer capacities.
- Check acknowledgement and fsync policy against complete and partial I/O failures.
