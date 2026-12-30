# FerrumDB server lifecycle

Phase 6E bounds the number of client workers, tracks their lifetimes and provides a local drain operation. Both the default mutex and experimental dedicated engine use the same policy. Both engines share the public command dispatcher.

## Configuration

The executable uses [ServerConfig](../src/server.rs). Public CLI timeouts are whole seconds. Library callers use `Duration` and can use subsecond values.

| Option | Default | Meaning |
| --- | --- | --- |
| `--bind` | 127.0.0.1 | Numeric IP address. Any other than loopback prints a warning |
| `--port` | 6380 | Zero selects a free port |
| `--engine` | mutex | mutex or dedicated |
| `--queue-capacity` | 1024 | Dedicated inbox only, 1–65,536 messages |
| `--max-clients` | 128 | Positive maximum concurrently admitted physical sockets |
| `--idle-timeout` | 0 | Zero disables idle expiry |
| `--write-timeout` | 30 | Positive deadline for sending one encoded response |
| `--shutdown-grace` | 5 | Positive drain window before forcing socket shutdown |
| `--interactive` | off | Listen for shutdown or quit on local stdin |

The CLI rejects duplicate, missing, unknown, negative and overflowing options. Use `--help` or `--version` alone. Start one instance at a time on any given port.

```sh
cargo run --release -- --max-clients 128
cargo run --release -- --max-clients 64 --idle-timeout 30 --interactive
cargo run --release -- --engine dedicated --queue-capacity 128 --max-clients 64 --port 0 --interactive
```

In interactive mode, type `shutdown` or `quit` followed by Enter in the **server terminal**. EOF or an input error also requests shutdown in this mode. A terminal reader cannot keep the process alive after a server failure because the main thread never waits on a blocked input join. Normal mode never reads stdin. There is no remote SHUTDOWN command.

## Signals

SIGTERM, SIGINT and SIGHUP on Unix, and Ctrl+C and Ctrl+Break on Windows, start the same drain as a typed `shutdown`. The exit code is 0 after a graceful stop. A repeated signal changes nothing, so a second Ctrl+C does not stop the server sooner. A signal that arrives while the server is still recovering its files ends the process with exit code 1. No client has been served at that point, and [recovery tolerates being interrupted](persistence.md). The automatic Windows check uses Ctrl+Break, the only one of the two that can be sent to a single process. Closing the console window gives no such guarantee: Windows may end the process before the drain finishes. SIGKILL, and `Stop-Process` or Task Manager on Windows, still end the process at once.

`nohup` does not protect the server from a closing terminal, because the server handles SIGHUP itself. Use a service manager, `setsid` or a container.

The standard library has no signal API, and this project forbids unsafe code, so the executable uses the small [`ctrlc`](https://crates.io/crates/ctrlc) crate. It is the only direct runtime dependency. It runs the callback on an ordinary thread, where taking a lock is safe. The library never installs a handler, so programs that embed the server keep control of their own signals.

## Admission and worker ownership

Phase 6D could block in accept, read or write indefinitely. A finished worker's handle could remain until a later accept, which dropped the handle without observing panics. Connection accounting could wait for the database mutex or the dedicated inbox. A fatal accept error could leave live workers detached. The new [listener](../src/server.rs) owns a nonblocking socket and a [bounded registry](../src/server/workers.rs) and checks worker and engine health on each iteration. A condition variable waits up to 5 ms on an empty accept queue. A shutdown request wakes it immediately. New socket arrivals can incur this polling delay.

```mermaid
flowchart TD
    A[TCP accept] --> B{Phase and active count}
    B -->|Draining| C[Count shutdown rejection and close]
    B -->|At capacity| D[Count rejection and try one error write]
    B -->|Available| E[Update counts and create permit]
    E --> F{Worker spawn}
    F -->|Success| G[Worker owns permit and socket]
    F -->|Failure| H[Drop unstarted closure]
    G -->|Exit or unwind| I[Drop permit]
    H --> I
    I --> J[Return slot and count closure]
```

A short [lifecycle mutex](../src/lifecycle.rs) serializes the phase check, reservation and counter updates. A single admission transaction avoids a check-then-increment race and makes related counters observable together. The lock never spans a socket operation, database access, channel send or join. The listener can reject a connection while the owner inbox is full. A rejected peer gets one nonblocking attempt to send `-ERR max number of clients reached\r\n`. An early disconnect, partial write or OS reset can prevent delivery. Rejections never create workers.

An admitted worker owns a non-cloneable `ConnectionPermit`. Its initial reason is spawn failure. The worker changes this on entry. Normal EOF, protocol or socket failure, timeout, shutdown and unwinding all release the same permit through `Drop`. A failed spawn drops the unstarted closure and its captured permit. Panics that abort a whole process cannot run these destructors.

The listener alone owns the registry. Each entry holds a join handle and a weak reference to the worker's socket. This avoids keeping the socket open after worker exit. The listener upgrades a weak reference briefly to interrupt I/O. A finished handle is joined and removed. Dropping a join handle would detach the worker. During rapid churn an exiting worker can release a permit just before its handle becomes joinable. The listener reaps that handle before growing the registry past the configured limit.

## Clients and accounting

`INFO CLIENTS` is an optional case-insensitive selector. The network section order is Server, Clients, Memory, Stats, Keyspace. Duplicate selectors collapse, unknown names are ignored and the default, ALL, DEFAULT and EVERYTHING include Clients. The payload uses CRLF lines and is one RESP2 bulk string. Standalone command dispatch without a server runtime omits this section.

| Field | Counts |
| --- | --- |
| `connected_clients` | Current permits, including the querying connection and reserved worker slots |
| `maxclients` | Configured limit |
| `ferrumdb_peak_clients` | Largest simultaneous permit count |
| `ferrumdb_accepted_connections` | Every successful OS accept, also reported as `total_connections_received` in Stats |
| `ferrumdb_admitted_connections` | All permit grants, including failures after reservation |
| `ferrumdb_rejected_connections` | At capacity, regardless of error delivery |
| `ferrumdb_shutdown_rejections` | Accepted sockets that raced the shutdown transition and received no permit |
| `ferrumdb_closed_connections` | All released permits |
| `ferrumdb_normal_closes` | Clean peer EOF at a frame boundary |
| `ferrumdb_idle_disconnects` | Expired read inactivity windows |
| `ferrumdb_worker_creation_failures` | Admitted worker closures dropped before entry on spawn failure |
| `ferrumdb_write_timeouts` | Terminal response write timeouts |

Before lifetime counters saturate, accepted equals admitted plus capacity and shutdown rejections. Admitted equals active plus closed. Closure reasons are subsets of closed. For example, terminal protocol errors and forced disconnects count as closed without incrementing normal EOF. TCP handshakes refused or abandoned before accept do not count. A connection pool can consume several permits.

INFO copies all lifecycle fields under one lock without scanning sockets or keys. The same copy supplies the port and accepted total in other sections. Client counts can change independently of the engine's serialized command and storage snapshot. INFO continues to exclude itself from completed command totals. The lifecycle lock is never held while acquiring a database guard.

## Read and write deadlines

A worker measures waiting for inbound bytes with a monotonic `Instant`. A positive read, including a partial RESP2 frame, renews activity. A fresh wait begins after processing the current bytes and writing responses. Database work, queue waits and blocked response writes do not consume the idle allowance. Reads use a bounded poll interval of at most 100 ms even with idle expiry disabled. Interrupted, WouldBlock and TimedOut reads recheck elapsed time and shutdown. The OS and scheduling can delay expiry. A client slowly sending partial frames can keep a slot alive. Idle expiry is unrelated to key expiration.

For writes the worker switches its socket to nonblocking mode after encoding. Replies to pipelined commands that arrived in one read share a send. One monotonic time budget covers the complete buffer, from its first send attempt through the final bytes accepted by the OS. The worker advances by actual bytes written, tries at most 64 KiB per syscall, retries interruptions, and briefly parks on WouldBlock. A partial write never resets the budget. A timeout or terminal error ends the connection. Kernel acceptance does not prove that the peer consumed the response. A per-call timeout alone could let repeated small advances extend the full response indefinitely.

Every client socket sets `TCP_NODELAY`. A pipeline can need more than one send, and with Nagle's algorithm on, the second send waited for the client's delayed ACK, about 40 ms on Linux. [Measured effect](reliability.md#small-replies-waited-for-an-ack)

Commands that already ran keep their replies when a protocol error, a shutdown or an engine failure ends the pipeline early. The worker sends those replies before it closes the connection. After a failed send it discards the buffer and never resends, because some bytes may already have left.

The socket worker owns the response and holds no database guard during delivery. A mutation survives a failed reply for the remaining lifetime of this server. There is no retry or rollback after ambiguous delivery.

## Errors while accepting

An error from `accept`, such as running out of file descriptors, leaves the server running. It reports the first error of each episode on standard error, keeps serving the connected clients, and tries again after 50 ms or as soon as a connection closes. Waiting peers stay in the operating system's backlog. Callers that supply their own finite source of streams still receive the error.

## Shutdown policy

```mermaid
stateDiagram-v2
    [*] --> Running
    Running --> Draining: First shutdown request or fatal error
    Draining --> Draining: Repeated request keeps original deadline
    Draining --> Stopped: Join workers then finish engine
    Stopped --> [*]
```

1. `ShutdownHandle::shutdown()` takes the admission mutex, records the first monotonic drain instant and publishes an atomic flag with Release ordering. Subsequent calls return false and preserve the deadline. Workers use Acquire loads. Normal counter snapshots always use the mutex.
2. The listener stops accepting and drops its listening socket. A worker admits **one** command when it has decoded a frame and its final Acquire check observes running. This includes a command about to wait for the database lock or for a full inbox. Unchecked buffered pipeline entries, incomplete frames and unread bytes have no execution guarantee.
3. The listener interrupts reads with `Shutdown::Read`. Workers already executing or writing may complete the current reply. Idle readers leave without treating a local shutdown as protocol truncation. A peer with unread input may observe a reset instead of EOF.
4. If workers remain when grace expires, the listener attempts `Shutdown::Both` on remaining live sockets. The outcome distinguishes grace expiry and the number of forced socket shutdown attempts. Terminal write failures do not re-execute commands.
5. The listener joins all workers. Mutex workers release their guards normally. The dedicated owner continues consuming the bounded channel through this step. It uses nonblocking reply delivery, so abandoned workers cannot block it. Only after worker senders are gone does the listener request owner shutdown and join it. A poisoned mutex or failed owner returns an error. There is no replacement database.
6. The handle reaches Stopped. A successful `run()` returns final client statistics, workers joined, worker panics, grace expiry and forced socket count. A worker panic is reported and the CLI returns failure. A grace expiry reports `grace-expired` even when all joins eventually succeed. Fatal engine or listener errors return `io::Error`.

**Grace bounds the wait before socket interruption.** It cannot guarantee that a CPU-bound command, thread cleanup or join finishes by that time. Rust cannot safely force-kill arbitrary running threads. A slow accepted command can extend process lifetime. Without persistence, shutdown discards the data. With a journal, it ends with a final file sync. [Durability](persistence.md)

## Embedding and verification

```rust
use ferrumdb::server::{Server, ServerConfig};
use std::thread;

fn main() -> std::io::Result<()> {
    let mut config = ServerConfig::default();
    config.address.set_port(0);
    let server = Server::bind(config)?;
    let control = server.shutdown_handle();
    let task = thread::spawn(move || server.run());
    // Supply a clone of control to the embedding application's stop callback.
    control.shutdown();
    let outcome = task.join().map_err(|_| std::io::Error::other("server panicked"))??;
    assert_eq!(outcome.clients.active, 0);
    Ok(())
}
```

Use `Server` for an interruptible listener. Existing `serve` and `serve_with_engine` support caller-owned iterators. They cannot interrupt a blocking external iterator. Finite input exhaustion lets existing clients finish naturally and respects preconfigured socket read limits.

```sh
cargo test --test server_lifecycle
cargo build --release
python -B examples/connection_management.py
python -B examples/connection_management.py --stress
```

The demonstration uses three slots, one second of idle time and private ephemeral ports. It verifies rejection, replacement, INFO, idle EOF, interactive shutdown, process exit and port reuse. Stress mode holds 32 simultaneous attempts per wave for eight waves against 16 slots, checks every admitted client, then verifies the server with a final PING. Both modes run both engines. The optional redis-py scripts also cover both engines.

A limit on sockets is only one resource bound. Per-client thread stacks, large decoded frames and output buffers, the kernel backlog and the in-memory dataset can still exhaust resources. A dedicated queue limit counts messages rather than bytes. There is no authentication and no TLS. Keep this educational server on loopback. [Security and exposure](reliability.md#security-and-exposure)
