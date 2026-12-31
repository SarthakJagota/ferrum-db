# Testing and verification

How to run every check, from a quick look at a live server to the full suites that [CI](../.github/workflows/ci.yml) runs. Results are in the [reliability report](reliability.md) and the [compatibility matrix](compatibility.md).

## Try the server

Keep `cargo run` open. In a second terminal, run the Python 3 demonstrations. They use only the standard library. On Windows, `py -3` can replace `python`.

```sh
python examples/resp2_client.py
python examples/database_client.py
python -B examples/concurrent_clients.py --clients 10 --operations 100
```

The [concurrent demo](../examples/concurrent_clients.py) keeps one coordinator and ten workers connected by default. Each worker checks a shared value, competes for a key with SET NX, writes a private key and increments a common counter 100 times. The coordinator verifies every reply from 1 through 1,000 exactly once, reads INFO STATS and removes only the demo's uniquely prefixed keys. Statistics include all activity since server startup. Use `--port` for another loopback port. This checks correctness. For storage measurements see [benchmarks](benchmarks.md).

The [smoke client](../examples/resp2_client.py) checks four exact replies on one socket, including a pipeline of `PING hello` and a binary `ECHO`. It loops over short reads, closes the write side and checks for EOF. A mismatch, timeout or premature disconnect produces a nonzero exit code.

The [database client](../examples/database_client.py) prints INFO before insertion, MEMORY and KEYSPACE after writes, STATS and filtered sections after a pipeline, and MEMORY after cleanup. It records the starting DBSIZE, then checks repeated binary and UTF-8 appends, byte lengths, empty strings and arithmetic on appended digits. It verifies appended data, MSET results and a negative counter after reconnecting. It pipelines all four integer commands and checks GET and MGET, signed operands, overflow, invalid numbers and recovery. It also verifies bounded arrays, binary and empty values, duplicate positions, conditional writes, invalid batches and unsupported options. It checks a unique key prefix before writing, removes its own keys and verifies that DBSIZE returns to the baseline. Other clients changing the key count between connections can affect this check. Each client exits with a nonzero status on a mismatch.

If `redis-cli` is installed and supports `-2`, try these RESP2 commands against a fresh local FerrumDB process. Each invocation opens its own connection.

```sh
redis-cli -2 -h 127.0.0.1 -p 6380 PING
redis-cli -2 -h 127.0.0.1 -p 6380 PING hello
redis-cli -2 -h 127.0.0.1 -p 6380 ECHO FerrumDB
redis-cli -2 -h 127.0.0.1 -p 6380 SET demo:name Sarthak
redis-cli -2 -h 127.0.0.1 -p 6380 GET demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 EXISTS demo:name demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 DEL demo:name demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 GET demo:name
redis-cli -2 -h 127.0.0.1 -p 6380 MSET demo:a 1 demo:b 2
redis-cli -2 -h 127.0.0.1 -p 6380 MGET demo:a demo:b demo:missing
redis-cli -2 -h 127.0.0.1 -p 6380 SET demo:a 10 NX
redis-cli -2 -h 127.0.0.1 -p 6380 SET demo:a 10 XX
redis-cli -2 -h 127.0.0.1 -p 6380 DEL demo:a demo:b
```

Expect `PONG`, `hello`, `FerrumDB`, `OK`, `Sarthak`, `2`, `1` and a null reply for the first eight calls. The remaining five return `OK`, `["1", "2", nil]`, a null reply, `OK` and `2`. These examples are for manual checks.

## Independent client verification

The optional [redis-py check](../tests/redis_interop.py) runs both engines in turn on private loopback ports, exercises all 23 server commands and stops each process. It requires no separately running Redis instance. Run from the repository root in PowerShell.

~~~powershell
cargo build --release
python -m venv target/interop-env
.\target\interop-env\Scripts\python.exe -m pip --require-virtualenv install --require-hashes -r tests/requirements-interop.txt
.\target\interop-env\Scripts\python.exe -B tests/redis_interop.py
.\target\interop-env\Scripts\python.exe -B tests/redis_concurrency.py
~~~

On Linux or macOS use `target/interop-env/bin/python` for the last three commands. The optional package stays under Git-ignored `target/`. The server and standard-library demos have no Python package dependency.

The verified configuration uses `protocol=2`, `db=0`, `driver_info=None`, one connection per pool and `pipeline(transaction=False)`. The [concurrent check](../tests/redis_concurrency.py) starts a separate private server and uses ten independent pools plus a coordinator. It verifies cross-client reads, atomic increments, conditional writes, pipeline error isolation and cleanup. Default driver metadata caused two optional CLIENT SETINFO errors on connection. The client ignored them and continued. See the [compatibility matrix](compatibility.md) for tested syntax and known gaps.

## Comparison with Redis and reliability checks

The [differential test](../tests/redis_differential.py) compares every reply with a real `redis-server` that you supply. The [reliability checks](../tests/reliability.py) need only Python and a release build. Both start private servers and stop them. See the [compatibility and reliability report](reliability.md) for results, defects found and limits.

```sh
cargo build --release
python -B tests/reliability.py
python3 -B tests/redis_differential.py --redis-server /path/to/redis-server
```

## Development checks

Install `rustfmt` and Clippy with `rustup component add rustfmt clippy` if your toolchain is missing them.

These are the steps that [CI](../.github/workflows/ci.yml) runs on Linux and Windows. `Cargo.lock` fixes every dependency version. To match CI's compiler, run `rustup toolchain install 1.100.1` and put `+1.100.1` after `cargo`. Run the test suites one at a time, because some tests have time limits.

```sh
cargo fmt --check
cargo check --locked
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
cargo test --locked --release
cargo test --locked --all-features
cargo build --locked --release
python -B -m unittest discover -s tests -p "test_*.py"
python -B tests/reliability.py --seconds 5
cargo bench --locked --bench storage -- --test
docker build --tag ferrumdb:dev .
python -B tests/docker_smoke.py --image ferrumdb:dev
python -B tests/check_docs.py
```

The last one checks every relative link and heading anchor in the documentation. Add `--external` to request the web links too. CI leaves those out, because other sites can fail for their own reasons.

The benchmark command runs each benchmark once to prove that it works. CI records no timings, because shared machines are too noisy.

Run `cargo test --test concurrency` for coordinated TCP races. Add `-- --test-threads=1` to run the tests one at a time while each test still uses concurrent clients.

Run `cargo test --lib command::tests` to check dispatch without sockets or `cargo test --test tcp_server` for TCP exchanges. Run `cargo test --lib --test resp2_decoder --test resp2_incremental` for decoder checks or `cargo test --test resp2_encoder` for the encoder. Networking tests bind to `127.0.0.1:0` so the OS assigns a free port to each test. You can run them while the server is listening on port 6380.

## Command properties

`cargo test --test command_properties` checks fragmented pipelines against sequential execution and an independent four-slot model. The eight integration properties include append-created keys, byte lengths, distinct counts, signed arithmetic against an independent `i128` model, operand rejection, ordered batches, NX and XX membership, and invalid MSET and DEL requests. Two command unit properties check MGET wire sizes and append histories with small limits. Run `python -B tests/test_database_client.py` for the demonstration parser checks. Each property defaults to 256 cases with seed `314159`. To run 2,000 cases per property in PowerShell, use a separate terminal or clear the settings afterward.

```powershell
$env:PROPTEST_RNG_SEED = '271828'
$env:PROPTEST_CASES = '2000'
cargo test --release --test command_properties
cargo test --release --lib command::tests::batches::predicted_bulk_array_size_matches_encoding -- --exact
cargo test --release --lib command::tests::strings_and_size::bounded_appends_match_concatenation_or_preserve_all_state -- --exact
Remove-Item Env:PROPTEST_RNG_SEED, Env:PROPTEST_CASES
```

In Git Bash prefix each Cargo invocation with `PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000`. Keep useful failure seeds in `tests/command_properties.proptest-regressions`.

## Storage tests

Run `cargo test --test storage_stats` for public statistics checks and `cargo test --lib storage::stats::tests` for full-map comparisons, stress tests and two generated properties. The accounting properties use the same case counts and seeds as the other suites. Failure seeds are saved in `src/storage/stats/tests.proptest-regressions`.

`cargo test --test storage --test storage_operations --test storage_properties` runs deterministic API tests and 12 properties. Run `cargo test --doc` for both storage examples. Each property uses 256 cases with seed `314159` by default. To isolate the linear reference model, run `cargo test --test storage_properties operations_match_linear_model -- --exact`.

For 2,000 cases per property, use a second seed. Keep useful failure seeds in `tests/storage_properties.proptest-regressions`.

**Git Bash**

```bash
PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000 cargo test --release --lib storage::stats::tests
PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000 cargo test --release --test storage_properties
```

**PowerShell**

```powershell
$env:PROPTEST_RNG_SEED = '271828'
$env:PROPTEST_CASES = '2000'
cargo test --release --lib storage::stats::tests
cargo test --release --test storage_properties
Remove-Item Env:PROPTEST_RNG_SEED, Env:PROPTEST_CASES
```

## Generated protocol tests

`cargo test --test resp2_properties` runs seven in-memory properties with 256 cases each. The default seed is `314159`. The test-only `proptest` dependency generates bounded frame trees, binary payloads, uneven fragments and pipelines. Existing unit and integration tests cover exact wire examples, malformed input, state transitions and full protocol limits. See the [testing strategy](architecture.md#phase-3d-protocol-testing) for the generator bounds and checks.

The first command in each example selects one property. The extended run uses 2,000 cases per property and a second seed. To replay a failure, use the same seed, case count, property name and locked versions.

**Git Bash**

```bash
cargo test --test resp2_properties fragmentation_independence -- --exact
PROPTEST_RNG_SEED=271828 PROPTEST_CASES=2000 cargo test --release --test resp2_properties
```

**PowerShell**

```powershell
cargo test --test resp2_properties fragmentation_independence -- --exact
$env:PROPTEST_RNG_SEED = '271828'
$env:PROPTEST_CASES = '2000'
cargo test --release --test resp2_properties
Remove-Item Env:PROPTEST_RNG_SEED, Env:PROPTEST_CASES
```

On failure, proptest tries smaller inputs and prints the minimized example. Keep useful seeds in `tests/resp2_properties.proptest-regressions`. Cargo reruns them with the property suite. Add a small deterministic regression test for a confirmed bug so the example survives generator changes.
