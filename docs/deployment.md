# Installing and running FerrumDB

**FerrumDB has no authentication, access control or TLS. Never make it reachable from an untrusted network.** Anyone who can connect can read, change and delete all data. By default it listens on 127.0.0.1 only.

## From source

Rust 1.89 or newer is required.

```sh
cargo install --locked --path .
ferrumdb --help
```

## Configurations

There is no configuration file. Every setting is a command-line option.

| Use | Command |
| --- | --- |
| In memory | `ferrumdb` |
| Persistent | `ferrumdb --appendonly yes --aof-file ferrumdb.aof --appendfsync everysec` |
| Cache | `ferrumdb --maxmemory 64MiB --maxmemory-policy allkeys-lru` |

`--appendfsync always` is the default and syncs before each reply. `everysec` is faster and can lose about the last second of writes in a power failure. [Persistence](persistence.md) · [Eviction](eviction.md) · [All limits and timeouts](server-lifecycle.md)

`--maxmemory` counts keys and values. The process uses more memory than that. On Linux, glibc can also keep memory after large values are deleted: after repeatedly writing and deleting three 16 MiB values at once, the process stayed at up to about 150 MiB and did not grow further. With `MALLOC_MMAP_THRESHOLD_=1048576` in the environment it returned to 3 MiB. The effect of that setting on speed was not measured, so it is not a default.

## Docker

No image is published. Build it from the repository.

```sh
docker build --tag ferrumdb:dev .
```

In memory:

```sh
docker run --rm --name ferrumdb --publish 127.0.0.1:6380:6380 ferrumdb:dev
```

Persistent, with a named volume:

```sh
docker run --detach --name ferrumdb --publish 127.0.0.1:6380:6380 \
  --volume ferrumdb-data:/data \
  ferrumdb:dev --appendonly yes --aof-file ferrumdb.aof --appendfsync everysec
```

Options after the image name are added to the server's command line. The same three configurations are in [compose.yaml](../compose.yaml):

```sh
docker compose up --build persistent
```

### Network

Inside the container the server listens on 0.0.0.0, because Docker cannot forward a port to the container's own loopback address. It prints a warning about this. What limits access is the `127.0.0.1:` in `--publish`. **`--publish 6380:6380` without it opens the port on every interface of the host**, and Docker's rules can bypass the host's firewall. Other containers on the same Docker network can always connect.

### Data

`/data` is the working directory and a volume. Give journals and snapshots relative names and they land there. Nothing is stored unless you enable a journal or snapshots.

Without `--volume`, Docker creates an anonymous volume, which is easy to lose. The server runs as user and group 65532. A new named volume gets the right owner. A host directory mounted there on Linux must be writable by 65532.

### Health check

The image has no shell or `redis-cli`, so the server checks itself: `ferrumdb --health-check 127.0.0.1:6380` sends PING and exits with 0 only if it gets PONG within two seconds. Docker runs it every 10 seconds. Three things to know:

- Each check is a normal connection. It fails while all `--max-clients` slots are taken.
- During the first 30 seconds failures do not count. Replaying a very large journal can take longer. Raise `--health-start-period` then.
- Plain Docker reports an unhealthy container and does not restart it.

### Stopping

`docker stop` sends SIGTERM. The server finishes the commands in progress, syncs the journal and exits with 0. It allows clients 5 seconds by default, within Docker's 10. If you raise `--shutdown-grace`, raise `docker stop --timeout` too. [Signals](server-lifecycle.md#signals)

### What is in the image

The first stage compiles a release build with the locked dependencies. The second holds the stripped executable on [distroless](https://github.com/GoogleContainerTools/distroless) Debian 13: glibc, certificates and time zones, without a shell or package manager. Both base images are pinned by digest. The build context is an allow list in [.dockerignore](../.dockerignore), so journals, `.git` and local files cannot enter it.

The Dockerfile pins its inputs. It does not promise byte-identical images. Pinned images also get no security updates until someone changes the digest.

[docker_smoke.py](../tests/docker_smoke.py) checks the user, the files, the health check, all three signals, persistence across containers and the cache configuration. It runs the containers with a read-only root, no capabilities and no privilege escalation. These options are also in compose.yaml and are good defaults for `docker run`.

## Continuous integration

[ci.yml](../.github/workflows/ci.yml) runs on pushes to `main`, on pull requests and on request. It covers formatting, check, Clippy, the three Rust suites and the Python and reliability checks. All but formatting run on both Linux and Windows. Linux also runs the redis-py checks, the oldest supported Rust version, every benchmark once, and the image checks.

The workflow token can only read the repository. Actions are pinned to commits. No timings are recorded and nothing is published.
