# FerrumDB development status

## Phase 7D

Active expiration runs in bounded batches on both engines. The ordered index has one entry per physically stored volatile key. The default schedule removes up to 128 keys every 100 ms, while a zero interval disables the scheduled cleaner. [Index and maintenance design](expiration.md#active-expiration)

Phase 7D verification passed 323 default Rust tests, 323 release tests, 327 all-feature tests and 25 Python tests. Both redis-py scripts passed on both engines. The loopback demonstration reclaimed 1,000 unvisited keys per engine and preserved all four persistent controls. [Demonstration and measurement](expiration.md#observed-demonstration-and-measurement)

## Phase 7C

FerrumDB 0.1.0 serves 21 RESP2 commands. The mutex is the default execution engine and the dedicated database owner is experimental. Both engines share the same SET implementation and in-memory storage.

SET accepts NX or XX and one of EX, PX, EXAT, PXAT or KEEPTTL. The server validates the suffix before accessing the key. Value and deadline changes are atomic with respect to other commands. Deadlines are absolute Unix milliseconds and are checked when a command accesses a key. [Expiration behavior](expiration.md) · [Compatibility matrix](compatibility.md)

Phase 7C verification passed 315 default Rust tests, 315 release tests, 319 all-feature tests and 25 Python tests. The Rust suites exercise the deterministic clock, both engines and an independent model for histories containing SET expiration options. The optional redis-py scripts verified all 21 commands on both engines, including concurrent SET NX with an expiration. Run the live session demo with `python -B examples/expiration.py` while FerrumDB listens on loopback.

The server also uses lazy expiration on foreground access. Due records remain in physical counts until reclaimed. Disk persistence, eviction and replication are future work.
