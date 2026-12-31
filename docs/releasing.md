# Releasing

Nothing here runs automatically. The owner decides on the license and version and publishes the release.

## Before the first release

1. **Choose a license** and add it as `LICENSE`. Set `license` in `Cargo.toml`, and update the License section of the [README](../README.md) and [CONTRIBUTING.md](../CONTRIBUTING.md). Without a license, others may not use the code, so do not publish binaries either.
2. **Turn on private vulnerability reporting** in the repository settings, under Security. [SECURITY.md](../SECURITY.md) refers to it.

## Version

0.1.0 is the version in `Cargo.toml` and suits the first release. 1.0.0 would promise a stable public interface: commands and replies, options, the journal and snapshot formats, INFO fields, and the Rust library. That promise is not ready:

- The library exposes many internal types, and its interface was never reviewed for stability.
- The dedicated engine is experimental.
- There is no authentication, and adding it may change options and connection behavior.
- No release has been used by anyone else yet.

## Build and check

1. In [CHANGELOG.md](../CHANGELOG.md), turn Unreleased into the version and date. Update "Supported versions" in SECURITY.md and the note on binaries in the README.
2. Commit, push, and wait for CI to pass on that commit.
3. In a **fresh clone** of that commit, build on Windows with Rust 1.100.1:

   ```powershell
   python -B scripts/package_release.py
   ```

4. Build for Linux from another fresh clone. The program then needs glibc 2.34 or newer. It was tested on Ubuntu 22.04 and Debian 12, and does not start on Debian 11:

   ```sh
   docker run --rm --volume "$PWD:/src" rust:1.100.1-slim-bookworm sh -c \
     'apt-get update -q && apt-get install -qy git python3 &&
      git config --global --add safe.directory "*" && git clone /src /build && cd /build &&
      python3 -B scripts/package_release.py --output /src/target/dist'
   ```

5. Put both archives into `target/dist` of one clone and write the checksums:

   ```sh
   python -B scripts/package_release.py --checksums
   ```

The script refuses uncommitted changes, removes local paths from the program, starts and stops the program once, and adds the licenses of everything compiled into it. Archives built twice are not guaranteed to be identical.

## Publish

These steps are public and hard to undo:

1. Tag the commit: `git tag --annotate v0.1.0 --message "FerrumDB 0.1.0"`, then `git push origin v0.1.0`.
2. Create a GitHub release for the tag. Paste the changelog section, and attach both archives and `SHA256SUMS`.
3. Download the files again and check them with `sha256sum --check SHA256SUMS`.

`publish = false` in `Cargo.toml` prevents an accidental upload to crates.io.
