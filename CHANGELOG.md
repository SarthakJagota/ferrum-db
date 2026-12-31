# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versions will follow [Semantic Versioning](https://semver.org). Before 1.0.0, a minor version may change commands, options, file formats or the library.

## Unreleased

Nothing has been released yet. This is the content planned for the first release.

### Added

- RESP2 server with pipelining and 23 commands: APPEND, DBSIZE, DECR, DECRBY, DEL, ECHO, EXISTS, EXPIRE, FERRUMDB.COMPACT, GET, INCR, INCRBY, INFO, MGET, MSET, PERSIST, PEXPIRE, PING, PTTL, SAVE, SET, STRLEN and TTL.
- Conditions and lifetimes for SET (NX, XX, EX, PX, EXAT, PXAT, KEEPTTL) and conditions for EXPIRE and PEXPIRE (NX, XX, GT, LT).
- Expiration on access and in a bounded background task.
- Append-only journal with three sync policies, strict recovery, and optional repair of an incomplete tail with a backup.
- Snapshots, explicit restore, and journal compaction.
- Memory budget with the `noeviction`, `allkeys-lru`, `allkeys-lfu` and `volatile-ttl` policies.
- Mutex engine (default) and experimental dedicated engine.
- Client limit, idle and write timeouts, and graceful shutdown on SIGTERM, SIGINT, SIGHUP and Windows Ctrl+C.
- `--bind`, with a warning for addresses other than loopback, and `--health-check`.
- Docker image definition, Compose examples and CI on Linux and Windows.
- Release packaging with checksums and dependency licenses.

### Fixed

- `examples/database_client.py` failed after INFO gained its Clients section. The reliability checks now run the demonstration clients.

### Security

- There is no authentication or TLS. The server listens on 127.0.0.1 by default. [SECURITY.md](SECURITY.md)
