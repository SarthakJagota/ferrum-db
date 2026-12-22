"""Optional concurrent redis-py verification against a private release server."""

from concurrent.futures import ThreadPoolExecutor
from threading import Barrier

import redis

from redis_interop import check, local_server

CLIENTS = 10
OPERATIONS = 100


def verify(port):
    options = dict(host="127.0.0.1", port=port, protocol=2, db=0, driver_info=None,
                   decode_responses=False, max_connections=1,
                   socket_timeout=5, socket_connect_timeout=5)
    ready = Barrier(CLIENTS, timeout=10)
    keys = [f"worker-{i}".encode("ascii") for i in range(CLIENTS)]

    def worker(i):
        # Each context owns its pool. Keep every connection open until all are ready.
        with redis.Redis(**options) as client:
            if not client.ping() or client.get("name") != b"sarthak":
                raise AssertionError(f"Worker {i} failed PING or cross-client GET")
            ready.wait()
            won = client.set("winner", keys[i], nx=True, px=60_000)
            if won is not True and won is not None:
                raise AssertionError(f"Unexpected SET NX reply {won!r}")
            with client.pipeline(transaction=False) as pipe:
                pipe.set(keys[i], keys[i]).get(keys[i])
                if i == 0:
                    pipe.execute_command("INCR", "invalid")
                for _ in range(OPERATIONS):
                    pipe.execute_command("INCR", "counter")
                pipe.ping()
                results = pipe.execute(raise_on_error=False)
            if results[:2] != [True, keys[i]] or results[-1] is not True:
                raise AssertionError(f"Worker {i} received out-of-order pipeline replies")
            if i == 0:
                failure = results.pop(2)
                if (not isinstance(failure, redis.ResponseError)
                        or str(failure) != "value is not an integer or out of range"
                        or not client.ping()):
                    raise AssertionError(f"Unexpected error recovery {failure!r}")
            increments = results[2:-1]
            if len(increments) != OPERATIONS or any(type(n) is not int for n in increments):
                raise AssertionError(f"Worker {i} received invalid INCR replies")
            if increments != sorted(increments):
                raise AssertionError(f"Worker {i} received reordered increments")
            return won, increments

    with redis.Redis(**options) as control:
        check("Initialize shared values", control.mset(
            {"name": b"sarthak", "counter": b"0", "invalid": b"text"}), True)
        with ThreadPoolExecutor(max_workers=CLIENTS) as pool:
            results = list(pool.map(worker, range(CLIENTS)))
        print(f"{len(results)} independent clients passed PING, shared GET and ordered pipelines")
        winners = [keys[i] for i, (won, _) in enumerate(results) if won]
        check("SET NX winners", len(winners), 1)
        check("GET winner", control.get("winner"), winners[0])
        remaining = control.pttl("winner")
        print(f"Winner PTTL -> {remaining!r}")
        if not 0 < remaining <= 60_000:
            raise AssertionError(f"SET NX winner is missing its deadline: {remaining!r}")
        check("Independent values", control.mget(keys), keys)
        increments = sorted(n for _, values in results for n in values)
        total = CLIENTS * OPERATIONS
        check("Every INCR reply exactly once", increments == list(range(1, total + 1)), True)
        check("GET counter", control.get("counter"), str(total).encode("ascii"))
        check("Value after failed INCR", control.get("invalid"), b"text")
        stats = control.info("stats")
        check("Independent connections including control", stats["total_connections_received"], CLIENTS + 1)
        clients = control.info("clients")
        check("Peak concurrent clients", clients["ferrumdb_peak_clients"], CLIENTS + 1)
        check("Below limit without rejection", clients["ferrumdb_rejected_connections"], 0)
        check("Rejected NX", stats["ferrumdb_rejected_conditional_writes"], CLIENTS - 1)
        check("Isolated pipeline error", stats["ferrumdb_command_errors"], 1)
        check("Protocol errors", stats["ferrumdb_protocol_errors"], 0)
        check("Deleted keys", control.delete("name", "winner", "counter", "invalid", *keys), CLIENTS + 4)

    with redis.Redis(**options) as fresh:
        check("DBSIZE after closing all clients and reconnecting", fresh.dbsize(), 0)
        check("Fresh connection", fresh.info("stats")["total_connections_received"], CLIENTS + 2)


if __name__ == "__main__":
    for selected in ("mutex", "dedicated"):
        with local_server(selected) as (tcp_port, _):
            verify(tcp_port)
    print("Concurrent RESP2 checks passed on both engines. Isolated servers stopped.")
