# Contributing

Bug reports and questions are welcome as [issues](https://github.com/SarthakJagota/ferrum-db/issues). Report security problems as described in [SECURITY.md](SECURITY.md) instead.

**The project has no license yet.** Please ask in an issue before you write code, because the terms for contributions are not settled.

## Reporting a bug

Include the version or commit, the operating system, the command-line options, the exact commands sent, and what you expected. If Redis behaves differently, say which Redis version you compared. Do not attach journals or snapshots that contain private data.

## Making a change

1. For anything larger than a small fix, open an issue first.
2. Read the page on that topic in the [documentation](docs/README.md).
3. Add a test that fails without your change. Prefer tests that do not depend on timing.
4. Run the checks below.
5. Update the documentation and the Unreleased section of [CHANGELOG.md](CHANGELOG.md).

```sh
cargo fmt --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --all-features
cargo build --locked --release
python -B -m unittest discover -s tests -p "test_*.py"
python -B tests/reliability.py --seconds 5
python -B tests/check_docs.py
```

Run the Rust suites one at a time, because some tests have time limits. [All checks](docs/testing.md)

## Rules the code keeps

- No unsafe Rust. The compiler enforces this.
- The library uses only the standard library. A new dependency needs a strong reason.
- Each command is atomic, on both engines.
- No database lock is held during socket I/O.
- Keys and values are arbitrary bytes, never assumed to be text.
- Lengths and times use checked arithmetic, and memory accounting stays exact.
- Differences from Redis are deliberate and listed in the [compatibility matrix](docs/compatibility.md).
- Published benchmark data is never edited or replaced. Add new results beside it, with their method. Never state a number that was not measured.
