//! Real loopback sockets, including a capacity-one dedicated inbox. Synchronize
//! on replies, observed counters or deadlines, never on scheduler timing.
use ferrumdb::protocol::{Frame, encode};
use ferrumdb::server::{Engine, Phase, Server, ServerConfig, ShutdownHandle, ShutdownOutcome};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(8);
const ENGINES: [Engine; 2] = [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }];
const PING: &[u8] = b"*1\r\n$4\r\nPING\r\n";

struct Running {
    addr: SocketAddr,
    control: ShutdownHandle,
    done: mpsc::Receiver<ShutdownOutcome>,
    join: Option<thread::JoinHandle<()>>,
}

impl Running {
    fn new(engine: Engine, max_clients: usize, settings: impl FnOnce(&mut ServerConfig)) -> Self {
        let mut c = ServerConfig {
            engine,
            max_clients,
            ..Default::default()
        };
        c.address.set_port(0);
        settings(&mut c);
        let server = Server::bind(c).unwrap();
        let addr = server.local_addr().unwrap();
        let control = server.shutdown_handle();
        let (send, done) = mpsc::channel();
        let join = thread::spawn(move || {
            let _ = send.send(server.run().unwrap());
        });
        Self {
            addr,
            control,
            done,
            join: Some(join),
        }
    }

    fn connect(&self) -> Client {
        let s = TcpStream::connect_timeout(&self.addr, LIMIT).unwrap();
        s.set_read_timeout(Some(LIMIT)).unwrap();
        s.set_write_timeout(Some(LIMIT)).unwrap();
        s.set_nodelay(true).unwrap();
        Client(BufReader::new(s))
    }

    fn active(&self, count: usize) {
        let deadline = Instant::now() + LIMIT;
        while self.control.clients().active != count {
            assert!(
                Instant::now() < deadline,
                "expected {count} active, got {:?}",
                self.control.clients()
            );
            thread::park_timeout(Duration::from_millis(2));
        }
    }

    fn finish(mut self) -> ShutdownOutcome {
        self.control.shutdown();
        let out = self
            .done
            .recv_timeout(LIMIT)
            .expect("server did not drain before test deadline");
        self.join.take().unwrap().join().unwrap();
        assert_eq!(self.control.phase(), Phase::Stopped);
        assert!(!self.control.shutdown());
        let c = self.control.clients();
        assert_eq!(c, out.clients);
        assert_eq!(c.active, 0);
        assert!(c.peak <= c.max_clients);
        assert_eq!(c.admitted, c.closed);
        assert_eq!(c.accepted, c.admitted + c.rejected + c.shutdown_rejections);
        assert_eq!(out.workers_joined, c.admitted);
        assert_eq!(out.worker_panics, 0);
        out
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.control.shutdown();
    }
}

struct Client(BufReader<TcpStream>);
impl Client {
    fn call(&mut self, parts: &[&[u8]]) -> String {
        let frame = Frame::Array(
            parts
                .iter()
                .map(|p| Frame::BulkString(p.to_vec()))
                .collect(),
        );
        let mut wire = Vec::new();
        encode(&frame, &mut wire).unwrap();
        self.send(&wire);
        self.line()
    }

    fn send(&mut self, bytes: &[u8]) {
        self.0.get_mut().write_all(bytes).unwrap();
    }
    fn line(&mut self) -> String {
        let mut line = String::new();
        self.0.read_line(&mut line).unwrap();
        line
    }
    fn ping(&mut self) {
        self.send(PING);
        assert_eq!(self.line(), "+PONG\r\n");
    }
    fn info(&mut self, sections: &[&str]) -> String {
        let command = std::iter::once("INFO")
            .chain(sections.iter().copied())
            .map(|s| Frame::BulkString(s.as_bytes().to_vec()))
            .collect();
        let mut bytes = Vec::new();
        encode(&Frame::Array(command), &mut bytes).unwrap();
        self.send(&bytes);
        let header = self.line();
        let n: usize = header
            .strip_prefix('$')
            .unwrap()
            .trim_end()
            .parse()
            .unwrap();
        let mut body = vec![0; n + 2];
        self.0.read_exact(&mut body).unwrap();
        assert_eq!(&body[n..], b"\r\n");
        body.truncate(n);
        String::from_utf8(body).unwrap()
    }
    fn eof(&mut self) {
        assert_eq!(self.0.read(&mut [0]).unwrap(), 0);
    }
}

/// The idle deadline test compares real elapsed time with a 700 ms limit. With
/// a dozen of these servers in one process, thread starts and exits were seen to
/// stall for over a second on Windows, so it runs without the others.
static RUNNING: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[test]
fn default_limits_and_invalid_library_configurations() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    let c = ServerConfig::default();
    assert_eq!(c.address.to_string(), "127.0.0.1:6380");
    assert_eq!(c.engine, Engine::Mutex);
    assert_eq!(c.max_clients, 128);
    assert!(c.idle_timeout.is_zero());
    assert_eq!(c.write_timeout, Duration::from_secs(30));
    assert_eq!(c.shutdown_grace, Duration::from_secs(5));
    for invalid in [
        ServerConfig {
            max_clients: 0,
            ..c
        },
        ServerConfig {
            write_timeout: Duration::ZERO,
            ..c
        },
        ServerConfig {
            shutdown_grace: Duration::ZERO,
            ..c
        },
        ServerConfig {
            idle_timeout: Duration::MAX,
            ..c
        },
    ] {
        assert!(invalid.validate().is_err());
    }
}

#[test]
fn capacity_rejection_and_permit_recovery() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        for limit in [1, 3] {
            let s = Running::new(engine, limit, |_| {});
            let mut live: Vec<_> = (0..limit).map(|_| s.connect()).collect();
            for c in &mut live {
                c.ping();
            }
            let mut rejected = s.connect();
            assert_eq!(rejected.line(), "-ERR max number of clients reached\r\n");
            rejected.eof();
            for c in &mut live {
                c.ping();
            }
            live.pop();
            s.active(limit - 1);
            let mut new = s.connect();
            new.ping();
            let stats = s.control.clients();
            assert_eq!(
                (stats.active, stats.peak, stats.rejected),
                (limit, limit, 1)
            );
            assert_eq!(stats.normal_closes, 1);
            assert_eq!(stats.admitted, limit as u64 + 1);
            let out = s.finish();
            assert!(!out.grace_expired);
            assert_eq!(out.forced_sockets, 0);
        }
    }
}

#[test]
fn clients_info_snapshot_and_section_order() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let s = Running::new(engine, 2, |_| {});
        let mut client = s.connect();
        let mut other = s.connect();
        other.ping();
        assert!(s.connect().line().starts_with("-ERR max number"));
        let body = client.info(&["cLiEnTs", "clients"]);
        assert_eq!(
            body,
            concat!(
                "# Clients\r\nconnected_clients:2\r\nmaxclients:2\r\nferrumdb_peak_clients:2\r\n",
                "ferrumdb_accepted_connections:3\r\nferrumdb_admitted_connections:2\r\nferrumdb_rejected_connections:1\r\n",
                "ferrumdb_shutdown_rejections:0\r\nferrumdb_closed_connections:0\r\nferrumdb_normal_closes:0\r\n",
                "ferrumdb_idle_disconnects:0\r\nferrumdb_worker_creation_failures:0\r\nferrumdb_write_timeouts:0\r\n"
            )
        );
        for (args, expected) in [
            (["clients", "server"], ["# Server", "# Clients"]),
            (["MEMORY", "CLIENTS"], ["# Clients", "# Memory"]),
        ] {
            let body = client.info(&args);
            assert_eq!(
                body.lines()
                    .filter(|s| s.starts_with('#'))
                    .collect::<Vec<_>>(),
                expected
            );
        }
        let all = client.info(&[]);
        assert!(all.contains("total_connections_received:3\r\n"));
        assert!(all.contains("total_commands_processed:4\r\n"));
        drop(other);
        s.active(1);
        assert!(
            client
                .info(&["clients"])
                .contains("connected_clients:1\r\n")
        );
        s.finish();
    }
}

#[test]
fn malformed_truncated_and_abandoned_peers_return_permits() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let s = Running::new(engine, 1, |_| {});
        let mut bad = s.connect();
        bad.send(b"!\r\n");
        assert_eq!(bad.line(), "-ERR protocol error\r\n");
        bad.eof();
        s.active(0);
        let mut partial = s.connect();
        partial.send(&PING[..5]);
        partial.0.get_ref().shutdown(Shutdown::Write).unwrap();
        assert_eq!(partial.line(), "-ERR truncated request\r\n");
        partial.eof();
        s.active(0);
        let mut abandoned = s.connect();
        abandoned.ping();
        abandoned.send(PING);
        drop(abandoned);
        s.active(0);
        let mut last = s.connect();
        assert!(
            last.info(&["stats"])
                .contains("ferrumdb_protocol_errors:2\r\n")
        );
        assert_eq!(s.finish().clients.closed, 4);
    }
}

#[test]
fn idle_deadline_renews_on_partial_input_and_reclaims_capacity() {
    let _guard = RUNNING.write().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let s = Running::new(engine, 2, |c| c.idle_timeout = Duration::from_millis(700));
        let mut active = s.connect();
        let mut idle = s.connect();
        active.ping();
        idle.ping();
        // Advance a fragmented command over more than one idle period.
        // A bounded read on a separate silent connection supplies each interval.
        idle.0
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(190)))
            .unwrap();
        let mut sent = 0;
        for chunk in PING.chunks(3) {
            active.send(chunk);
            sent += chunk.len();
            if chunk.len() == 3 {
                match idle.0.read(&mut [0]) {
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                        ) => {}
                    Ok(0) => {
                        active.send(&PING[sent..]);
                        break;
                    }
                    other => panic!("unexpected idle read {other:?}"),
                }
            }
        }
        assert_eq!(active.line(), "+PONG\r\n");
        idle.0.get_ref().set_read_timeout(Some(LIMIT)).unwrap();
        idle.eof();
        s.active(1);
        assert!(
            active
                .info(&["clients"])
                .contains("ferrumdb_idle_disconnects:1\r\n")
        );
        s.connect().ping();
        assert_eq!(s.finish().clients.idle_disconnects, 1);
    }
}

#[test]
fn disabled_idle_survives_polling_and_incomplete_input_drains() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let s = Running::new(engine, 2, |_| {});
        let mut idle = s.connect();
        idle.ping();
        idle.0
            .get_ref()
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let err = idle.0.read(&mut [0]).unwrap_err();
        assert!(matches!(
            err.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ));
        idle.0.get_ref().set_read_timeout(Some(LIMIT)).unwrap();
        idle.ping();
        let mut partial = s.connect();
        partial.ping();
        partial.send(&PING[..6]);
        let out = s.finish();
        assert!(!out.grace_expired);
        assert_eq!(out.clients.idle_disconnects, 0);
        idle.eof();
        // Windows may reset the connection when shutdown races unread bytes.
        // Neither EOF nor reset may be preceded by a reply for the fragment.
        match partial.0.read(&mut [0]) {
            Ok(0) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("expected terminal close without reply, got {other:?}"),
        }
    }
}

#[test]
fn no_client_shutdown_is_idempotent_and_releases_port() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let mut port = 0;
        for _ in 0..5 {
            let s = Running::new(engine, 1, |c| c.address.set_port(port));
            port = s.addr.port();
            let addr = s.addr;
            let control = &s.control;
            let winners: usize = thread::scope(|scope| {
                let requests: Vec<_> = (0..8)
                    .map(|_| scope.spawn(|| usize::from(control.shutdown())))
                    .collect();
                requests.into_iter().map(|h| h.join().unwrap()).sum()
            });
            assert_eq!(winners, 1);
            assert_eq!(s.finish().workers_joined, 0);
            assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err());
        }
    }
}

// One small stored value produces a 16 MiB reply. Reading the header is
// evidence of actual execution and makes the shutdown boundary observable.
fn large_reply(client: &mut Client) {
    client.send(b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$65536\r\n");
    client.send(&[b'x'; 65536]);
    client.send(b"\r\n");
    assert_eq!(client.line(), "+OK\r\n");
    let mut batch = b"*257\r\n$4\r\nMGET\r\n".to_vec();
    for _ in 0..256 {
        batch.extend_from_slice(b"$1\r\nk\r\n");
    }
    batch.extend_from_slice(PING);
    client.send(&batch);
    assert_eq!(client.line(), "*256\r\n");
}

#[test]
fn slow_reader_write_deadline_releases_permit() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let s = Running::new(engine, 1, |c| c.write_timeout = Duration::from_millis(250));
        let mut slow = s.connect();
        large_reply(&mut slow);
        s.active(0);
        let mut new = s.connect();
        new.ping();
        assert!(
            new.info(&["clients"])
                .contains("ferrumdb_write_timeouts:1\r\n")
        );
        assert_eq!(s.finish().clients.write_timeouts, 1);
    }
}

#[test]
fn shutdown_drains_current_response_but_stops_buffered_pipeline() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let s = Running::new(engine, 2, |_| {});
        let mut c = s.connect();
        large_reply(&mut c);
        assert!(s.control.shutdown());
        let mut bytes = vec![0; 65536];
        for _ in 0..256 {
            assert_eq!(c.line(), "$65536\r\n");
            c.0.read_exact(&mut bytes).unwrap();
            assert!(bytes.iter().all(|&b| b == b'x'));
            assert_eq!(c.line(), "\r\n");
        }
        c.eof();
        let out = s.finish();
        assert!(!out.grace_expired);
        assert_eq!(out.forced_sockets, 0);
    }
}

#[test]
fn shutdown_forces_slow_reader_and_stops_admission() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let s = Running::new(engine, 3, |c| c.shutdown_grace = Duration::from_millis(200));
        let mut a = s.connect();
        let mut b = s.connect();
        large_reply(&mut a);
        large_reply(&mut b);
        assert!(s.control.shutdown());
        // TCP may finish its handshake before the listener observes the request.
        // It must never start a third worker.
        let late = TcpStream::connect_timeout(&s.addr, Duration::from_millis(200));
        let out = s.finish();
        assert!(out.grace_expired);
        assert_eq!(out.forced_sockets, 2);
        assert_eq!(out.clients.admitted, 2);
        assert_eq!(out.clients.write_timeouts, 0);
        drop(late);
    }
}

#[test]
fn active_expiry_progresses_under_tcp_traffic_with_both_engines() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, Ordering::Relaxed},
    };

    for engine in ENGINES {
        let server = Running::new(engine, 8, |c| {
            c.expiry_interval = Duration::from_millis(10);
            c.expiry_batch_size = 4;
        });
        let mut control = server.connect();
        assert_eq!(control.call(&[b"SET", b"keep", b"persistent"]), "+OK\r\n");
        assert_eq!(
            control.call(&[b"SET", b"renew", b"old", b"PX", b"1500"]),
            "+OK\r\n"
        );
        for i in 0..64 {
            assert_eq!(
                control.call(&[b"SET", format!("due-{i}").as_bytes(), b"x", b"PX", b"1500"]),
                "+OK\r\n"
            );
        }
        assert_eq!(control.call(&[b"DBSIZE"]), ":66\r\n");
        let start = Barrier::new(5);
        let stop = AtomicBool::new(false);
        let deadline = Instant::now() + LIMIT;
        let winners = thread::scope(|scope| {
            let jobs: Vec<_> = (0..4)
                .map(|id| {
                    let mut client = server.connect();
                    let (start, stop) = (&start, &stop);
                    scope.spawn(move || {
                        start.wait();
                        let mut completed = 0;
                        while !stop.load(Relaxed) && Instant::now() < deadline {
                            if id % 2 == 0 {
                                assert_eq!(client.call(&[b"GET", b"keep"]), "$10\r\n");
                                assert_eq!(client.line(), "persistent\r\n");
                            } else {
                                assert_eq!(
                                    client.call(&[
                                        b"SET", b"renew", b"current", b"XX", b"PX", b"10000"
                                    ]),
                                    "+OK\r\n"
                                );
                            }
                            completed += 1;
                        }
                        let reply =
                            client.call(&[b"SET", b"due-0", b"winner", b"PX", b"10000", b"NX"]);
                        assert!(matches!(reply.as_str(), "+OK\r\n" | "$-1\r\n"));
                        (completed, reply == "+OK\r\n")
                    })
                })
                .collect();
            start.wait();
            loop {
                if control.call(&[b"DBSIZE"]) == ":2\r\n" {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "{engine:?} did not reclaim unvisited keys"
                );
                thread::park_timeout(Duration::from_millis(4));
            }
            let stats = control.info(&["STATS"]);
            assert!(stats.contains("\r\nexpired_keys:64\r\n"), "{stats}");
            assert!(
                stats.contains("\r\nferrumdb_active_expirations:64\r\n"),
                "{stats}"
            );
            assert!(
                stats.contains("\r\nferrumdb_lazy_expirations:0\r\n"),
                "{stats}"
            );
            stop.store(true, Relaxed);
            jobs.into_iter()
                .map(|job| {
                    let (completed, won) = job.join().unwrap();
                    assert!(completed > 0);
                    usize::from(won)
                })
                .sum::<usize>()
        });
        assert_eq!(winners, 1);
        assert_eq!(control.call(&[b"GET", b"renew"]), "$7\r\n");
        assert_eq!(control.line(), "current\r\n");
        assert_eq!(control.call(&[b"DBSIZE"]), ":3\r\n");
        assert!(!server.finish().grace_expired);
    }
}

#[test]
fn disabled_active_expiry_preserves_lazy_reclamation_over_tcp() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let server = Running::new(engine, 2, |c| c.expiry_interval = Duration::ZERO);
        let mut client = server.connect();
        assert_eq!(
            client.call(&[b"SET", b"due", b"value", b"PX", b"10"]),
            "+OK\r\n"
        );
        // Wait beyond the TTL and normal maintenance tick before checking the physical count.
        thread::sleep(Duration::from_millis(200));
        assert_eq!(client.call(&[b"DBSIZE"]), ":1\r\n");
        assert!(
            client
                .info(&["STATS"])
                .contains("\r\nferrumdb_expiration_cycles:0\r\n")
        );
        assert_eq!(client.call(&[b"GET", b"due"]), "$-1\r\n");
        assert_eq!(client.call(&[b"DBSIZE"]), ":0\r\n");
        assert!(
            client
                .info(&["STATS"])
                .contains("\r\nferrumdb_lazy_expirations:1\r\n")
        );
        assert!(!server.finish().grace_expired);
    }
}

#[test]
fn shutdown_joins_both_engines_with_a_due_maintenance_backlog() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    for engine in ENGINES {
        let server = Running::new(engine, 4, |c| {
            c.expiry_interval = Duration::from_millis(25);
            c.expiry_batch_size = 1;
        });
        let mut client = server.connect();
        for i in 0..96 {
            assert_eq!(
                client.call(&[b"SET", format!("due-{i}").as_bytes(), b"x", b"PX", b"650"]),
                "+OK\r\n"
            );
        }
        let deadline = Instant::now() + LIMIT;
        loop {
            let stats = client.info(&["STATS"]);
            if !stats.contains("\r\nferrumdb_active_expirations:0\r\n") {
                break;
            }
            assert!(Instant::now() < deadline, "expected a maintenance cycle");
            thread::park_timeout(Duration::from_millis(2));
        }
        assert_ne!(client.call(&[b"DBSIZE"]), ":0\r\n");
        assert!(!server.finish().grace_expired);
        client.eof();
    }
}

#[test]
fn expiration_coexists_with_atomic_tcp_reads_writes_and_recreation() {
    let _guard = RUNNING.read().unwrap_or_else(|e| e.into_inner());
    use std::sync::{
        Barrier,
        atomic::{AtomicBool, Ordering::Relaxed},
    };

    for engine in ENGINES {
        let server = Running::new(engine, 8, |config| {
            config.expiry_interval = Duration::from_millis(10);
            config.expiry_batch_size = 8;
        });
        let mut control = server.connect();
        for key in [b"watch".as_slice(), b"counter"] {
            assert_eq!(
                control.call(&[b"SET", key, b"99", b"PX", b"1500"]),
                "+OK\r\n"
            );
        }
        for i in 0..128 {
            let key = format!("unvisited:{i}");
            assert_eq!(
                control.call(&[b"SET", key.as_bytes(), b"v", b"PX", b"1500"]),
                "+OK\r\n"
            );
        }
        for key in [b"append".as_slice(), b"refresh", b"churn"] {
            assert_eq!(
                control.call(&[b"SET", key, b"s", b"PX", b"30000"]),
                "+OK\r\n"
            );
        }
        assert_eq!(control.call(&[b"MSET", b"a", b"0", b"b", b"0"]), "+OK\r\n");
        assert_eq!(control.call(&[b"DBSIZE"]), ":135\r\n");

        let gate = Barrier::new(5);
        let stop = AtomicBool::new(false);
        let until = Instant::now() + LIMIT;
        let mut outcomes = thread::scope(|scope| {
            let sessions: Vec<_> = (0..4).map(|id| (id, server.connect())).collect();
            let jobs: Vec<_> = sessions
                .into_iter()
                .map(|(id, mut client)| {
                    let (gate, stop) = (&gate, &stop);
                    scope.spawn(move || {
                        let (mut turns, mut persisted) = (0, 0);
                        gate.wait();
                        while !stop.load(Relaxed) && Instant::now() < until {
                            match id {
                                0 => {
                                    match client.call(&[b"GET", b"watch"]).as_str() {
                                        "$2\r\n" => assert_eq!(client.line(), "99\r\n"),
                                        "$-1\r\n" => {}
                                        reply => panic!("unexpected GET reply {reply:?}"),
                                    }
                                    assert_eq!(client.call(&[b"MGET", b"a", b"b"]), "*2\r\n");
                                    assert_eq!(client.line(), "$1\r\n");
                                    let a = client.line();
                                    assert_eq!(client.line(), "$1\r\n");
                                    assert_eq!(a, client.line(), "MGET observed a torn MSET");
                                    match client.call(&[b"GET", b"churn"]).as_str() {
                                        "$1\r\n" => assert_eq!(client.line(), "s\r\n"),
                                        "$-1\r\n" => {}
                                        reply => panic!("unexpected generated value {reply:?}"),
                                    }
                                }
                                1 => {
                                    let value = [b'0' + (turns % 10) as u8];
                                    assert_eq!(
                                        client.call(&[b"MSET", b"a", &value, b"b", &value]),
                                        "+OK\r\n"
                                    );
                                }
                                2 => {
                                    assert_eq!(
                                        client.call(&[b"APPEND", b"append", b"x"]),
                                        format!(":{}\r\n", turns + 2)
                                    );
                                    assert_eq!(
                                        client.call(&[b"PEXPIRE", b"refresh", b"30000"]),
                                        ":1\r\n"
                                    );
                                }
                                3 => {
                                    match client.call(&[b"PERSIST", b"refresh"]).as_str() {
                                        ":1\r\n" => persisted += 1,
                                        ":0\r\n" => {}
                                        reply => panic!("unexpected PERSIST reply {reply:?}"),
                                    }
                                    assert_eq!(client.call(&[b"DEL", b"churn"]), ":1\r\n");
                                    assert_eq!(
                                        client.call(&[
                                            b"SET", b"churn", b"s", b"PX", b"30000", b"NX"
                                        ]),
                                        "+OK\r\n"
                                    );
                                }
                                _ => unreachable!(),
                            }
                            turns += 1;
                        }
                        let increment = client.call(&[b"INCR", b"counter"]);
                        let winner = client.call(&[
                            b"SET",
                            b"unvisited:0",
                            b"winner",
                            b"PX",
                            b"30000",
                            b"NX",
                        ]);
                        assert!(matches!(winner.as_str(), "+OK\r\n" | "$-1\r\n"));
                        (increment, winner == "+OK\r\n", id, turns, persisted)
                    })
                })
                .collect();
            gate.wait();
            loop {
                let stats = control.info(&["STATS"]);
                if stats.contains("\r\nexpired_keys:130\r\n") {
                    assert!(
                        stats.contains("\r\nferrumdb_active_expirations:129\r\n")
                            || stats.contains("\r\nferrumdb_active_expirations:130\r\n")
                    );
                    break;
                }
                assert!(
                    Instant::now() < until,
                    "maintenance stalled on {engine:?}: {stats}"
                );
                thread::park_timeout(Duration::from_millis(5));
            }
            // Only churn is allowed to be temporarily absent between DEL and SET.
            assert!(matches!(
                control.call(&[b"DBSIZE"]).as_str(),
                ":4\r\n" | ":5\r\n"
            ));
            stop.store(true, Relaxed);
            jobs.into_iter()
                .map(|job| job.join().unwrap())
                .collect::<Vec<_>>()
        });
        outcomes.sort_unstable();
        assert_eq!(
            outcomes
                .iter()
                .map(|row| row.0.as_str())
                .collect::<Vec<_>>(),
            [":1\r\n", ":2\r\n", ":3\r\n", ":4\r\n"]
        );
        assert_eq!(outcomes.iter().filter(|row| row.1).count(), 1);
        assert!(outcomes.iter().all(|row| row.3 > 0));
        assert!(outcomes.iter().any(|row| row.4 > 0));
        let appended = outcomes.iter().find(|row| row.2 == 2).unwrap().3;
        assert_eq!(
            control.call(&[b"STRLEN", b"append"]),
            format!(":{}\r\n", appended + 1)
        );
        let remaining = control.call(&[b"PTTL", b"append"]);
        assert!(
            remaining
                .trim_start_matches(':')
                .trim()
                .parse::<i64>()
                .unwrap()
                > 0
        );
        assert_eq!(control.call(&[b"DBSIZE"]), ":7\r\n");
        assert!(
            control
                .info(&["STATS"])
                .contains("\r\nexpired_keys:130\r\n")
        );
        assert!(!server.finish().grace_expired);
    }
}
