"""Optional redis-py RESP2 checks. Run after cargo build --release."""

import os
import queue
import subprocess
import threading
import time
from contextlib import contextmanager
from pathlib import Path
from tempfile import TemporaryDirectory
from uuid import uuid4

import redis


@contextmanager
def local_server(engine="mutex", *options):
    """Use a private server and let the OS select its loopback port."""
    root = Path(__file__).resolve().parents[1]
    target = Path(os.environ.get("CARGO_TARGET_DIR", root / "target"))
    binary = target / "release" / ("ferrumdb.exe" if os.name == "nt" else "ferrumdb")
    if not binary.is_file():
        raise RuntimeError("Build FerrumDB first with cargo build --release")
    process = subprocess.Popen(
        [str(binary), "--port", "0", "--engine", engine, *options], stdout=subprocess.PIPE, text=True,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    lines = queue.Queue()

    def read_startup():
        for _ in range(2):
            lines.put(process.stdout.readline().strip())

    reader = threading.Thread(target=read_startup, daemon=True)
    reader.start()
    try:
        banner = lines.get(timeout=10)
        address = lines.get(timeout=10)
        prefix = "Listening on 127.0.0.1:"
        if (not banner.startswith("FerrumDB v") or not address.startswith(prefix)
                or process.poll() is not None):
            raise RuntimeError(f"Unexpected startup output {banner!r} {address!r}")
        port = int(address.removeprefix(prefix))
        print(f"{banner} ({engine}) on 127.0.0.1:{port} with redis-py {redis.__version__} RESP2")
        yield port, banner.removeprefix("FerrumDB v")
    finally:
        if process.poll() is None:
            process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
        reader.join(timeout=5)
        process.stdout.close()


def check(label, actual, expected):
    if actual != expected:
        raise AssertionError(f"{label} expected {expected!r}, received {actual!r}")
    print(f"{label} -> {actual!r}")


def error(client, message, *args):
    try:
        client.execute_command(*args)
    except redis.ResponseError as exc:
        check(f"{args[0]} error", str(exc), message)
    else:
        raise AssertionError(f"Expected a Redis error for {args[0]}")


def verify(port, version):
    options = dict(host="127.0.0.1", port=port, protocol=2, db=0,
                   decode_responses=False, max_connections=1,
                   socket_timeout=5, socket_connect_timeout=5)
    prefix = b"ferrumdb:interop:" + uuid4().hex.encode("ascii") + b":"
    key, empty, number, missing = (prefix + k for k in (b"\0\xff", b"e", b"n", b"x"))
    binary = b"\0\xff\r\n"
    unicode_value = "é🦀"
    # Open one connection at a time here to isolate reconnect and setup counters.
    # redis_concurrency.py checks simultaneous clients against a separate server.
    with redis.Redis(**options, driver_info=None) as client:
        initial = client.info()
        check("No implicit setup commands", initial["total_commands_processed"], 0)
        check("INFO version", initial["ferrumdb_version"], version)
        check("INFO port", initial["tcp_port"], port)
        check("Default client limit", initial["maxclients"], 128)
        check("Connected clients", client.info("cLiEnTs")["connected_clients"], 1)
        check("Peak clients", client.info("server", "clients")["ferrumdb_peak_clients"], 1)
        check("Empty INFO KEYSPACE", client.info("keyspace"), {})
        check("PING", client.ping(), True)
        check("ECHO", client.echo(binary), binary)
        check("GET missing", client.get(missing), None)
        check("SET NX", client.set(key, binary, nx=True), True)
        check("SET NX rejected", client.set(key, b"x", nx=True), None)
        check("SET XX rejected", client.set(missing, b"x", xx=True), None)
        check("GET binary", client.get(key), binary)
        check("SET XX", client.set(key, unicode_value, xx=True), True)
        check("GET UTF-8", client.get(key), unicode_value.encode("utf-8"))
        check("STRLEN bytes", client.strlen(key), 6)
        check("MSET", client.mset({empty: b"", number: b"10"}), True)
        check("MGET", client.mget([number, empty, missing, number]), [b"10", b"", None, b"10"])
        check("APPEND", client.append(empty, binary), 4)
        check("DBSIZE", client.dbsize(), 3)
        check("EXISTS duplicates", client.exists(key, key, missing), 2)

        # redis-py convenience methods may substitute INCRBY or DECRBY.
        # Send each exact command name to test all four wire operations.
        check("INCR", client.execute_command("INCR", number), 11)
        check("DECR", client.execute_command("DECR", number), 10)
        check("INCRBY", client.execute_command("INCRBY", number, -15), -5)
        check("DECRBY", client.execute_command("DECRBY", number, -6), 1)
        check("SET maximum", client.set(number, 2**63 - 1), True)
        error(client, "increment or decrement would overflow", "INCR", number)
        check("GET after overflow", client.get(number), b"9223372036854775807")
        error(client, "value is not an integer or out of range", "INCR", empty)
        error(client, "wrong number of arguments for 'get' command", "GET")
        error(client, "unknown command", "UNKNOWN")
        with client.pipeline(transaction=False) as pipe:
            pipe.set(number, b"41").execute_command("INCR", number).get(number)
            pipe.append(key, b"!").strlen(key).dbsize()
            check("Non-transactional pipeline", pipe.execute(), [True, 42, b"42", 7, 7, 3])
        check("INFO KEYSPACE", client.info("keyspace")["db0"],
              {"keys": 3, "expires": 0, "avg_ttl": 0})
        selected = client.info("memory", "SeRvEr", "memory", "unknown")
        check("INFO MEMORY limit", selected["ferrumdb_max_string_bytes"], 16 * 1024 * 1024)
        check("INFO multiple sections", selected["tcp_port"], port)
        check("INFO filter excludes Stats", "total_commands_processed" in selected, False)
        check("INFO unsupported", client.info("unknown"), {})
        for alias in ("ALL", "DEFAULT", "EVERYTHING"):
            check(f"INFO {alias} field set matches", set(client.info(alias)) == set(initial) | {"db0"}, True)
        stats = client.info("stats")
        check("Command errors", stats["ferrumdb_command_errors"], 4)
        check("Storage failures", stats["ferrumdb_failed_mutations"], 2)
        check("Protocol errors", stats["ferrumdb_protocol_errors"], 0)
        verify_expiration(client, prefix + b"ttl:\0\xff")
        verify_set_expiration(client, prefix + b"set:\0\xff")
        verify_active_expiration(client, prefix)

    with redis.Redis(**options, driver_info=None) as client:
        check("GET after reconnect", client.get(empty), binary)
        check("Connections", client.info("stats")["total_connections_received"], 2)
        check("DEL", client.delete(key, number, empty, missing), 3)
        check("DBSIZE after cleanup", client.dbsize(), 0)
        before = client.info("stats")

    # Probe this library version's optional initialization separately.
    with redis.Redis(**options) as client:
        after = client.info("stats")
        print("Default RESP2 initialization errors ->",
              after["ferrumdb_command_errors"] - before["ferrumdb_command_errors"])
        check("PING after default initialization", client.ping(), True)
        error(client, "unknown command", "CLIENT", "SETINFO", "LIB-NAME", "probe")
        error(client, "unknown command", "HELLO", 2)
        check("PING after unsupported commands", client.ping(), True)


def verify_expiration(client, key):
    check("TTL missing", client.ttl(key), -2)
    check("PTTL missing", client.pttl(key), -2)
    check("PERSIST missing", client.persist(key), False)
    check("SET binary expiration key", client.set(key, b"value"), True)
    check("TTL persistent", client.ttl(key), -1)
    check("PEXPIRE GT rejects persistent key", client.pexpire(key, 60_000, gt=True), False)
    check("PEXPIRE XX LT rejects persistent key", client.pexpire(key, 60_000, xx=True, lt=True), False)
    check("PEXPIRE LT accepts persistent key", client.pexpire(key, 60_000, lt=True), True)
    check("PERSIST after PEXPIRE LT", client.persist(key), True)
    check("EXPIRE NX", client.expire(key, 60, nx=True), True)
    check("EXPIRE NX rejects volatile key", client.expire(key, 80, nx=True), False)
    check("PEXPIRE XX GT", client.pexpire(key, 120_000, xx=True, gt=True), True)
    check("EXPIRE XX LT", client.expire(key, 30, xx=True, lt=True), True)
    check("Mixed-case repeated XX", client.execute_command("pExPiRe", key, 30_000, "xX", "XX"), True)
    error(client, "NX and XX, GT or LT options at the same time are not compatible",
          "EXPIRE", key, 1, "NX", "GT")
    error(client, "GT and LT options at the same time are not compatible",
          "PEXPIRE", key, 1, "GT", "LT")
    remaining = client.pttl(key)
    print(f"PTTL volatile -> {remaining!r}")
    if not 0 < remaining <= 30_000:
        raise AssertionError(f"expected a live deadline up to 30000 ms, received {remaining!r}")
    check("INFO KEYSPACE records one deadline", client.info("keyspace")["db0"]["expires"], 1)
    check("PERSIST volatile", client.persist(key), True)
    check("PERSIST repeated", client.persist(key), False)
    check("PTTL after PERSIST", client.pttl(key), -1)
    check("GET after PERSIST", client.get(key), b"value")
    before = client.info("stats")
    check("PEXPIRE zero GT rejects persistent key", client.pexpire(key, 0, gt=True), False)
    check("PEXPIRE zero LT deletes persistent key", client.pexpire(key, 0, lt=True), True)
    check("PTTL after deletion", client.pttl(key), -2)
    check("GET after deletion", client.get(key), None)
    after = client.info("stats")
    check("Immediate expiration count delta", after["expired_keys"] - before["expired_keys"], 1)
    check("Explicit deletions after immediate expiration", after["ferrumdb_successful_deletions"],
          before["ferrumdb_successful_deletions"])


def verify_set_expiration(client, key):
    def live_time(label, actual, maximum):
        print(f"{label} -> {actual!r}")
        if type(actual) is not int or not 0 < actual <= maximum:
            raise AssertionError(f"{label} expected a live deadline up to {maximum}, received {actual!r}")
        return actual

    check("SET EX NX", client.set(key, b"token", nx=True, ex=60), True)
    seconds = live_time("TTL after SET EX", client.ttl(key), 60)
    check("SET KEEPTTL XX", client.set(key, b"new-token", xx=True, keepttl=True), True)
    live_time("TTL after SET KEEPTTL", client.ttl(key), seconds)
    check("GET after SET KEEPTTL", client.get(key), b"new-token")
    check("SET PX NX rejected", client.set(key, b"rejected", nx=True, px=1), None)
    check("SET plain clears deadline", client.set(key, b"permanent"), True)
    check("TTL after plain SET", client.ttl(key), -1)

    check("SET PX XX", client.set(key, b"relative", xx=True, px=60_000), True)
    live_time("PTTL after SET PX", client.pttl(key), 60_000)
    check("SET EXAT", client.set(key, b"seconds", exat=int(time.time()) + 60), True)
    live_time("TTL after SET EXAT", client.ttl(key), 60)
    target = time.time_ns() // 1_000_000 + 60_000
    check("SET XX before mixed-case PXAT",
          client.execute_command("SET", key, b"milliseconds", "xX", "pXaT", target), True)
    live_time("PTTL after SET PXAT", client.pttl(key), 60_000)
    error(client, "syntax error", "SET", key, b"bad", "PX", 10, "KEEPTTL")
    error(client, "invalid expire time in 'set' command", "SET", key, b"bad", "PXAT", 0)
    check("GET after invalid SET", client.get(key), b"milliseconds")
    check("SET PXAT in the past", client.set(key, b"past", pxat=1, xx=True), True)
    check("PTTL after SET PXAT in the past", client.pttl(key), -2)
    check("SET KEEPTTL NX creates a persistent key", client.set(key, b"fresh", nx=True, keepttl=True), True)
    check("PTTL after SET KEEPTTL on missing key", client.pttl(key), -1)
    check("DEL expiration fixture", client.delete(key), 1)


def verify_active_expiration(client, prefix):
    initial_count = client.dbsize()
    initial_stats = client.info("stats")
    keys = [prefix + f"unvisited:{i}".encode() for i in range(8)]
    with client.pipeline(transaction=False) as pipe:
        for key in keys:
            pipe.set(key, b"active TTL", px=600)
        check("Insert unvisited volatile keys", pipe.execute(), [True] * len(keys))
    check("Physical count before active cleanup", client.dbsize(), initial_count + len(keys))
    deadline = time.monotonic() + 6
    while client.dbsize() != initial_count:
        if time.monotonic() >= deadline:
            raise AssertionError("physical count still includes unvisited expired keys")
        time.sleep(.025)
    stats = client.info("stats")
    check("Active removals without accessing fixture keys",
          stats["ferrumdb_active_expirations"] - initial_stats["ferrumdb_active_expirations"], len(keys))
    check("Lazy removals during maintenance probe",
          stats["ferrumdb_lazy_expirations"] - initial_stats["ferrumdb_lazy_expirations"], 0)


def verify_remaining_options(engine):
    """Documented variations and limits that the main walkthrough does not reach."""
    with local_server(engine, "--maxmemory", "64MiB") as (port, _):
        with redis.Redis(host="127.0.0.1", port=port, protocol=2, driver_info=None, max_connections=1,
                         socket_timeout=10, socket_connect_timeout=5) as client:
            client.response_callbacks.pop("PING")  # redis-py turns every PING reply into a boolean
            check("PING message", client.execute_command("PING", b"\0\r\n\xff"), b"\0\r\n\xff")
            check("Mixed-case command", client.execute_command("pInG"), b"PONG")
            for command, arity in {"PING": 2, "ECHO": 0, "SET": 1, "GET": 0, "DEL": 0, "EXISTS": 0, "MSET": 1,
                                   "MGET": 0, "INCR": 0, "DECR": 0, "INCRBY": 1, "DECRBY": 1, "APPEND": 1,
                                   "STRLEN": 0, "DBSIZE": 1, "EXPIRE": 1, "PEXPIRE": 1, "TTL": 0, "PTTL": 0,
                                   "PERSIST": 0, "SAVE": 1, "FERRUMDB.COMPACT": 1}.items():
                error(client, f"wrong number of arguments for '{command.lower()}' command", command, *["x"] * arity)
            error(client, "SAVE requires --snapshot-file", "SAVE")
            error(client, "FERRUMDB.COMPACT requires append-only persistence", "FERRUMDB.COMPACT")

            check("Empty key and value", [client.set(b"", b""), client.get(b""), client.delete(b"")], [True, b"", 1])
            check("DEL counts a repeated key once", [client.set(b"k", b"v"), client.delete(b"k", b"k")], [True, 1])
            check("MSET keeps the last repeated value",
                  [client.execute_command("MSET", b"k", b"1", b"k", b"2"), client.get(b"k")], [True, b"2"])
            for options in (("NX", "NX"), ("XX", "XX"), ("NX", "XX"), ("KEEPTTL", "KEEPTTL"), ("EX", 9, "EX", 9),
                            ("EX", 9, "PX", 9), ("EXAT", 9, "KEEPTTL"), ("EX",), ("GET",), ("EX", "bad", "WAT")):
                error(client, "syntax error", "SET", b"k", b"changed", *options)
            for amount in ("", " 1", "+1", "01", "-0", "1.5", "1e3", 2**63):
                error(client, "value is not an integer or out of range", "INCRBY", b"k", amount)
                error(client, "value is not an integer or out of range", "DECRBY", b"k", amount)
                error(client, "value is not an integer or out of range", "EXPIRE", b"k", amount)
                error(client, "value is not an integer or out of range", "SET", b"k", b"changed", "PX", amount)
            error(client, "decrement would overflow", "DECRBY", b"k", -(2**63))
            error(client, "invalid expire time in 'expire' command", "EXPIRE", b"k", 2**63 - 1)
            error(client, "invalid expire time in 'pexpire' command", "PEXPIRE", b"k", 2**63 - 1)
            error(client, "unsupported expiration option", "EXPIRE", b"k", 9, "WAT")
            check("Value after every rejected command", [client.get(b"k"), client.ttl(b"k")], [b"2", -1])
            for name, milliseconds in ((client.expire, 1000), (client.pexpire, 1)):
                check(f"{name.__name__.upper()} NX XX GT LT",
                      [name(b"k", seconds * 1000 // milliseconds, **{option: True})
                       for option, seconds in (("xx", 200), ("nx", 200), ("gt", 100), ("lt", 300))],
                      [False, True, False, False])
                check(f"{name.__name__.upper()} negative duration removes", [name(b"k", -1), client.get(b"k")], [True, None])
                client.set(b"k", b"2")

            largest = os.urandom(16 * 1024 * 1024)
            check("SET 16 MiB", client.set(b"big", largest), True)
            check("GET 16 MiB matches", client.get(b"big") == largest, True)
            error(client, "string exceeds configured limit", "APPEND", b"big", b"x")
            error(client, "response exceeds configured limit", "MGET", b"big", b"big")
            check("STRLEN after rejected APPEND", client.strlen(b"big"), len(largest))
            check("Connection still usable", client.ping(), b"PONG")


def verify_idle(port):
    options = dict(host="127.0.0.1", port=port, protocol=2, driver_info=None,
                   max_connections=1, socket_timeout=5, socket_connect_timeout=5)
    with redis.Redis(**options) as idle, redis.Redis(**options) as observer:
        check("Pre-idle SET", idle.set("idle-check", b"alive"), True)
        check("Two live pools", observer.info("clients")["connected_clients"], 2)
        deadline = time.monotonic()+6
        while observer.info("clients")["ferrumdb_idle_disconnects"] == 0:
            if time.monotonic() >= deadline:
                raise AssertionError("idle client was not disconnected")
            time.sleep(.1)
        check("Only observer remains", observer.info("clients")["connected_clients"], 1)
        check("Same pool reconnects after idle expiration", idle.get("idle-check"), b"alive")
        check("Reconnected clients", observer.info("clients")["connected_clients"], 2)
        check("Admitted including reconnect", observer.info("clients")["ferrumdb_admitted_connections"], 3)


def verify_persistence(engine):
    with TemporaryDirectory(prefix="ferrumdb-redis-interop-") as directory:
        path = str(Path(directory) / "redis-py.aof")
        snapshot = str(Path(directory) / "redis-py.snap")
        queue_options = ("--queue-capacity", "1") if engine == "dedicated" else ()
        options = (*queue_options, "--appendonly", "yes", "--aof-file", path,
                   "--appendfsync", "always", "--aof-recovery", "strict",
                   "--snapshot-file", snapshot)

        def connect(port):
            return redis.Redis(host="127.0.0.1", port=port, protocol=2, driver_info=None,
                               max_connections=1, socket_timeout=5, socket_connect_timeout=5)

        with local_server(engine, *options) as (port, version):
            verify(port, version)
            with connect(port) as client:
                check("Persistent binary batch", client.mset({b"\0\xff": b"\r\n\0", b"other": b"data"}), True)
                check("Persistent expiration change", client.pexpire(b"other", 60_000), True)
                before = client.pttl(b"other")
                stats = client.info("persistence")
                check("Persistence policy", stats["ferrumdb_aof_fsync_policy"], "always")
                check("Synchronized before ACK", stats["ferrumdb_aof_unsynced_records"], 0)
                check("SAVE through redis-py", client.save(), True)
                check("Synchronous AOF compaction", client.execute_command("FERRUMDB.COMPACT"), b"OK")
                compacted = client.info("persistence")
                check("Compaction counted", compacted["ferrumdb_aof_compaction_count"], 1)

        with local_server(engine, *options) as (port, _):
            with connect(port) as client:
                check("Binary batch recovered", client.mget(b"\0\xff", b"other"), [b"\r\n\0", b"data"])
                after = client.pttl(b"other")
                check("Absolute deadline recovered", 0 < after <= before <= 60_000, True)
                recovered = client.info("persistence")
                check("Replay count", recovered["ferrumdb_aof_replayed_records"],
                      compacted["ferrumdb_aof_current_file_records"])

        with local_server(engine, *queue_options, "--restore-snapshot", snapshot) as (port, _):
            with connect(port) as client:
                check("Binary batch restored from snapshot", client.mget(b"\0\xff", b"other"),
                      [b"\r\n\0", b"data"])
                check("Absolute snapshot deadline", 0 < client.pttl(b"other") <= before, True)


def verify_memory_budget(engine):
    with local_server(engine, "--maxmemory", "8B", "--maxmemory-policy", "noeviction") as (port, _):
        with redis.Redis(host="127.0.0.1", port=port, protocol=2, driver_info=None,
                         max_connections=1, socket_timeout=5, socket_connect_timeout=5) as client:
            check("SET fills logical budget", client.set(b"a", b"1234567"), True)
            check("SET NX fails its condition", client.set(b"a", b"overflow", nx=True), None)
            try:
                client.mset({b"a": b"old", b"b": b"1234"})
            except redis.exceptions.OutOfMemoryError:
                print("MSET exceeded maxmemory -> OutOfMemoryError")
            else:
                raise AssertionError("expected Redis-style OOM")
            check("OOM preserves atomic MSET targets", client.mget(b"a", b"b"), [b"1234567", None])
            info = client.info("memory")
            check("INFO maxmemory", info["maxmemory"], 8)
            check("INFO maxmemory policy", info["maxmemory_policy"], "noeviction")
            check("Exact usage", info["ferrumdb_accounted_memory_bytes"], 8)
            check("One OOM rejection", info["ferrumdb_memory_rejections"], 1)
            check("DEL frees memory", client.delete(b"a"), 1)
            check("Write after DEL", client.set(b"b", b"other"), True)


def verify_eviction(engine):
    # Four entries of one key byte and one value byte fit. a is the oldest
    # and the most used. b has the nearest deadline.
    survivors = {"allkeys-lru": [None, b"2", b"3", b"4", b"5"],
                 "allkeys-lfu": [b"1", None, b"3", b"4", b"5"],
                 "volatile-ttl": [b"1", None, b"3", b"4", b"5"]}
    for policy, expected in survivors.items():
        with local_server(engine, "--maxmemory", "8", "--maxmemory-policy", policy) as (port, _):
            with redis.Redis(host="127.0.0.1", port=port, protocol=2, driver_info=None,
                             max_connections=1, socket_timeout=5, socket_connect_timeout=5) as client:
                check("SET a", client.set(b"a", b"1", ex=2000), True)
                check("GET a twice", [client.get(b"a"), client.get(b"a")], [b"1", b"1"])
                check("SET b", client.set(b"b", b"2", ex=1000), True)
                check("MSET c d", client.mset({b"c": b"3", b"d": b"4"}), True)
                check("SET e evicts one key", client.set(b"e", b"5"), True)
                check(f"{policy} survivors", client.mget(b"a", b"b", b"c", b"d", b"e"), expected)
                try:
                    client.set(b"big", b"123456")
                except redis.exceptions.OutOfMemoryError:
                    print("SET larger than maxmemory -> OutOfMemoryError")
                else:
                    raise AssertionError("expected OOM for an oversized value")
                check("Failed SET evicted nothing", client.dbsize(), 4)
                check("INFO policy", client.info("memory")["maxmemory_policy"], policy)
                stats = client.info("stats")
                check("evicted_keys", stats["evicted_keys"], 1)
                check("expired_keys", stats["expired_keys"], 0)


if __name__ == "__main__":
    for selected in ("mutex", "dedicated"):
        with local_server(selected) as (tcp_port, package_version):
            verify(tcp_port, package_version)
        with local_server(selected, "--idle-timeout", "1", "--max-clients", "2") as (tcp_port, _):
            verify_idle(tcp_port)
        verify_remaining_options(selected)
        verify_persistence(selected)
        verify_memory_budget(selected)
        verify_eviction(selected)
    print("All 23 FerrumDB server commands verified on both engines. Isolated servers stopped.")
