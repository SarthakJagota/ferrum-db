# Security

FerrumDB is an educational project. No one has audited it independently, and it is not intended for production or for sensitive data.

## Where it is safe to run

FerrumDB assumes that **everyone who can connect is trusted**:

- on a computer whose users and programs you trust, listening on 127.0.0.1 (the default), or
- in a container whose port is published on 127.0.0.1 only, on a Docker network without untrusted containers.

Do not expose it to the internet or a shared network. `--bind` with any other address, and `docker run --publish 6380:6380` without `127.0.0.1:`, do exactly that. The server prints a warning, but it cannot prevent it.

## Known limitations

These are known and need no private report:

- **No authentication, access control, TLS or encryption at rest.** Anyone who can connect can read, change and delete everything, and can run SAVE and FERRUMDB.COMPACT.
- **Denial of service by a client.** A client can hold a connection slot, send large values, or use up to about 64 MiB of buffers that `--maxmemory` does not count. If the operating system refuses memory, the process ends.
- **Data files are trusted.** Checksums detect accidental damage. They do not detect deliberate changes by someone who can write to the files.
- **The key hashing seed is random for each server**, but no work has been done against timing attacks.

[Remaining technical limits](docs/reliability.md#remaining-limits)

## Supported versions

Only the newest commit on `main` receives fixes. There are no releases yet.

## Reporting a vulnerability

Examples are memory corruption, a crash caused by a small request, writes outside the configured files, or a journal that silently loses acknowledged writes.

1. Open the repository's [Security tab](https://github.com/SarthakJagota/ferrum-db/security) and choose **Report a vulnerability**. Only the maintainer can read such a report.
2. If that button is missing, open an [issue](https://github.com/SarthakJagota/ferrum-db/issues) that only asks for a private way to report. **Do not include any details of the problem.**

Please send the commit, the command-line options, and the smallest input that shows the problem. This is a personal project, so no response time is promised. Please allow time for a fix before you publish details.
