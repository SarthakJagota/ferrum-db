//! Exercise real RESP2 clients and restart isolated journals on both engines.
use ferrumdb::persistence::{AofConfig, FsyncPolicy};
use ferrumdb::protocol::{Frame, IncrementalDecoder, encode};
use ferrumdb::server::{Engine, Phase, Server, ServerConfig, ShutdownHandle, ShutdownOutcome};
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LIMIT: Duration = Duration::from_secs(8);
const ENGINES: [Engine; 2] = [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }];

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fs::create_dir_all("target").unwrap();
        loop {
            let path = PathBuf::from(format!(
                "target/aof-integration-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("{e}"),
            }
        }
    }

    fn config(&self, policy: FsyncPolicy) -> AofConfig {
        AofConfig {
            path: self.0.join("restart.aof"),
            policy,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("restart.aof"));
        let _ = fs::remove_dir(&self.0);
    }
}

fn config(engine: Engine, active: bool) -> ServerConfig {
    let mut config = ServerConfig {
        engine,
        expiry_interval: if active {
            Duration::from_millis(10)
        } else {
            Duration::ZERO
        },
        expiry_batch_size: 1,
        ..ServerConfig::default()
    };
    config.address.set_port(0);
    config
}

struct Running {
    address: SocketAddr,
    control: ShutdownHandle,
    finished: mpsc::Receiver<io::Result<ShutdownOutcome>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Running {
    fn new(server: Server) -> Self {
        let address = server.local_addr().unwrap();
        let control = server.shutdown_handle();
        let (send, finished) = mpsc::channel();
        let thread = thread::spawn(move || {
            let _ = send.send(server.run());
        });
        Self {
            address,
            control,
            finished,
            thread: Some(thread),
        }
    }

    fn client(&self) -> Client {
        let socket = TcpStream::connect_timeout(&self.address, LIMIT).unwrap();
        socket.set_read_timeout(Some(LIMIT)).unwrap();
        socket.set_write_timeout(Some(LIMIT)).unwrap();
        socket.set_nodelay(true).unwrap();
        Client {
            socket: BufReader::new(socket),
            decoder: IncrementalDecoder::new(),
        }
    }

    fn finish(mut self) {
        self.control.shutdown();
        let result = self
            .finished
            .recv_timeout(LIMIT)
            .expect("server did not stop")
            .unwrap();
        self.thread.take().unwrap().join().unwrap();
        assert_eq!(self.control.phase(), Phase::Stopped);
        assert_eq!(result.worker_panics, 0);
        assert_eq!(result.clients.active, 0);
        assert!(!result.grace_expired);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.control.shutdown();
        if let Some(thread) = self.thread.take()
            && self.finished.recv_timeout(LIMIT).is_ok()
        {
            let _ = thread.join();
        }
    }
}

struct Client {
    socket: BufReader<TcpStream>,
    decoder: IncrementalDecoder,
}
impl Client {
    fn call(&mut self, args: &[&[u8]]) -> Frame {
        let request = Frame::Array(args.iter().map(|bytes| bulk(bytes)).collect());
        let mut wire = Vec::new();
        encode(&request, &mut wire).unwrap();
        self.socket.get_mut().write_all(&wire).unwrap();
        loop {
            let bytes = self.socket.fill_buf().unwrap();
            assert!(!bytes.is_empty(), "connection closed before response");
            let (used, frame) = self.decoder.feed(bytes).unwrap();
            self.socket.consume(used);
            if let Some(frame) = frame {
                return frame;
            }
        }
    }

    fn ok(&mut self, args: &[&[u8]]) {
        assert_eq!(
            self.call(args),
            Frame::SimpleString("OK".into()),
            "{args:?}"
        );
    }

    fn int(&mut self, args: &[&[u8]], expected: i64) {
        assert_eq!(self.call(args), Frame::Integer(expected), "{args:?}");
    }

    fn info(&mut self, section: &[u8]) -> String {
        let Frame::BulkString(text) = self.call(&[b"INFO", section]) else {
            panic!("expected INFO")
        };
        String::from_utf8(text).unwrap()
    }
}

fn bulk(bytes: &[u8]) -> Frame {
    Frame::BulkString(bytes.to_vec())
}

fn metric(text: &str, name: &str) -> u64 {
    text.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(field, _)| *field == name)
        .unwrap_or_else(|| panic!("missing {name} in {text}"))
        .1
        .parse()
        .unwrap()
}

fn time_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

fn wait_until_due(deadline: u128) {
    let limit = Instant::now() + LIMIT;
    while time_ms() < deadline {
        assert!(Instant::now() < limit, "wall clock did not reach deadline");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn restart_preserves_applied_results_binary_data_and_absolute_deadlines() {
    for (engine, policy) in ENGINES
        .into_iter()
        .zip([FsyncPolicy::Always, FsyncPolicy::No])
    {
        let tmp = Scratch::new();
        let aof = tmp.config(policy);
        let cfg = config(engine, false);
        let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut client = first.client();
        let key = b"\0\xff\r\n";
        client.ok(&[b"SET", key, b"\xff\0"]);
        client.int(&[b"APPEND", key, b"\r\n"], 4);
        client.int(&[b"INCR", b"n"], 1);
        client.int(&[b"INCRBY", b"n", b"5"], 6);
        client.int(&[b"DECR", b"n"], 5);
        client.int(&[b"DECRBY", b"n", b"2"], 3);
        client.ok(&[b"MSET", b"one", b"1", b"empty", b"", b"one", b"final"]);
        client.ok(&[b"SET", b"gone", b"value"]);
        client.int(&[b"DEL", b"gone", b"gone"], 1);
        client.ok(&[b"SET", b"overflow", b"9223372036854775807"]);
        let before = client.info(b"PERSISTENCE");
        assert_eq!(
            client.call(&[b"SET", key, b"bad", b"NX"]),
            Frame::NullBulkString
        );
        assert_eq!(
            client.call(&[b"SET", b"missing", b"bad", b"XX"]),
            Frame::NullBulkString
        );
        assert!(matches!(
            client.call(&[b"INCR", b"overflow"]),
            Frame::Error(_)
        ));
        client.int(&[b"EXPIRE", b"missing", b"1"], 0);
        assert_eq!(client.info(b"PERSISTENCE"), before);

        let shortly = time_ms() + 600;
        let deadline = shortly.to_string();
        for key in [
            b"persisted".as_slice(),
            b"replaced",
            b"due-at-boot",
            b"lazy",
        ] {
            client.ok(&[b"SET", key, b"old", b"PXAT", deadline.as_bytes()]);
        }
        client.int(&[b"PERSIST", b"persisted"], 1);
        client.ok(&[b"SET", b"replaced", b"new"]);
        client.ok(&[b"SET", b"timed", b"old", b"EX", b"60"]);
        client.ok(&[b"SET", b"timed", b"kept", b"KEEPTTL", b"XX"]);
        client.ok(&[b"SET", b"assigned", b"v", b"NX"]);
        client.int(&[b"PEXPIRE", b"assigned", b"60000", b"NX"], 1);
        client.int(&[b"EXPIRE", b"assigned", b"60", b"XX"], 1);
        client.ok(&[b"SET", b"immediate", b"v"]);
        client.int(&[b"PEXPIRE", b"immediate", b"0"], 1);
        let Frame::Integer(prior_ttl) = client.call(&[b"PTTL", b"timed"]) else {
            panic!("expected TTL")
        };
        wait_until_due(shortly);
        let pre_lazy = client.info(b"PERSISTENCE");
        assert_eq!(client.call(&[b"GET", b"lazy"]), Frame::NullBulkString);
        let state = client.info(b"PERSISTENCE");
        assert_eq!(
            metric(&state, "ferrumdb_aof_records_written"),
            metric(&pre_lazy, "ferrumdb_aof_records_written") + 1
        );
        first.finish();
        let size = fs::metadata(&aof.path).unwrap().len();
        assert_eq!(size, metric(&state, "aof_current_size"));

        let second = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut client = second.client();
        client.int(&[b"DBSIZE"], 9);
        for (key, value) in [
            (key.as_slice(), b"\xff\0\r\n".as_slice()),
            (b"n", b"3"),
            (b"one", b"final"),
            (b"empty", b""),
            (b"overflow", b"9223372036854775807"),
            (b"persisted", b"old"),
            (b"replaced", b"new"),
            (b"timed", b"kept"),
            (b"assigned", b"v"),
        ] {
            assert_eq!(client.call(&[b"GET", key]), bulk(value));
        }
        for key in [
            b"missing".as_slice(),
            b"gone",
            b"due-at-boot",
            b"lazy",
            b"immediate",
        ] {
            assert_eq!(client.call(&[b"GET", key]), Frame::NullBulkString);
        }
        client.int(&[b"PTTL", b"replaced"], -1);
        client.int(&[b"PTTL", b"persisted"], -1);
        let Frame::Integer(ttl) = client.call(&[b"PTTL", b"timed"]) else {
            panic!("expected TTL")
        };
        assert!(ttl > 0 && ttl < prior_ttl, "{ttl} vs {prior_ttl}");
        let stats = client.info(b"STATS");
        assert_eq!(metric(&stats, "ferrumdb_expiration_index_entries"), 2);
        assert_eq!(metric(&stats, "ferrumdb_successful_writes"), 0);
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_dataset_bytes"),
            91
        );
        let recovered = client.info(b"PERSISTENCE");
        assert_eq!(metric(&recovered, "aof_current_size"), size);
        assert_eq!(metric(&recovered, "ferrumdb_aof_records_written"), 0);
        assert_eq!(
            metric(&recovered, "ferrumdb_aof_replayed_records"),
            metric(&state, "ferrumdb_aof_records_written")
        );
        assert!(!recovered.contains(&aof.path.to_string_lossy().to_string()));
        second.finish();
        assert_eq!(fs::metadata(&aof.path).unwrap().len(), size);
    }
}

#[test]
fn active_expiration_is_journaled_without_key_access_on_both_engines() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let aof = tmp.config(FsyncPolicy::No);
        let cfg = config(engine, true);
        let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut client = first.client();
        client.ok(&[b"SET", b"keep", b"v"]);
        let timestamp = (time_ms() + 450).to_string();
        for key in [b"a", b"b", b"c"] {
            client.ok(&[b"SET", key, b"value", b"PXAT", timestamp.as_bytes()]);
        }
        client.int(&[b"DBSIZE"], 4);
        let limit = Instant::now() + LIMIT;
        while client.call(&[b"DBSIZE"]) != Frame::Integer(1) {
            assert!(Instant::now() < limit, "maintenance stalled");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            metric(&client.info(b"STATS"), "ferrumdb_lazy_expirations"),
            0
        );
        assert_eq!(
            metric(&client.info(b"PERSISTENCE"), "ferrumdb_aof_records_written"),
            7
        );
        first.finish();
        let second = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
        let mut client = second.client();
        client.int(&[b"DBSIZE"], 1);
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_replayed_records"
            ),
            7
        );
        second.finish();
    }
}

#[test]
fn incomplete_or_damaged_mset_record_prevents_startup_without_changing_file() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let aof = tmp.config(FsyncPolicy::No);
        let cfg = config(engine, false);
        let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut client = first.client();
        client.ok(&[b"SET", b"previous", b"ok"]);
        client.ok(&[b"MSET", b"a", b"1", b"b", b"2"]);
        first.finish();
        let complete = fs::read(&aof.path).unwrap();
        let mut checksum = complete.clone();
        *checksum.last_mut().unwrap() ^= 1;
        for (damaged, reason) in [
            (&complete[..complete.len() - 1], "truncated"),
            (&checksum[..], "checksum"),
        ] {
            fs::write(&aof.path, damaged).unwrap();
            let error = Server::bind_with_aof(cfg, aof.clone())
                .err()
                .expect("damaged AOF accepted");
            assert!(error.to_string().contains(reason), "{error}");
            assert_eq!(fs::read(&aof.path).unwrap(), damaged);
        }
    }
}

#[test]
fn disabled_subprocess_reports_disabled_and_creates_no_default_file() {
    let tmp = Scratch::new();
    let cfg = config(Engine::Mutex, false);
    let server = Running::new(Server::bind(cfg).unwrap());
    let mut client = server.client();
    assert_eq!(metric(&client.info(b"PERSISTENCE"), "aof_enabled"), 0);
    client.ok(&[b"SET", b"k", b"value"]);
    assert_eq!(metric(&client.info(b"PERSISTENCE"), "aof_current_size"), 0);
    server.finish();

    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_ferrumdb"))
        .args(["--appendonly", "no", "--port", "0", "--interactive"])
        .current_dir(&tmp.0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + LIMIT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("disabled server did not stop after stdin EOF");
        }
        thread::sleep(Duration::from_millis(5));
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", out);
    assert!(!tmp.0.join("ferrumdb.aof").exists());
}

#[test]
fn concurrent_writes_replay_in_database_order_on_both_engines() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let aof = tmp.config(FsyncPolicy::No);
        let cfg = config(engine, false);
        let live = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut observed = thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|_| {
                    let mut client = live.client();
                    scope.spawn(move || {
                        (0..40)
                            .map(|_| {
                                let Frame::Integer(n) = client.call(&[b"INCR", b"counter"]) else {
                                    panic!("expected counter")
                                };
                                n
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            workers
                .into_iter()
                .flat_map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        observed.sort_unstable();
        assert_eq!(observed, (1..=160).collect::<Vec<_>>());
        live.finish();
        let restart = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
        let mut client = restart.client();
        assert_eq!(client.call(&[b"GET", b"counter"]), bulk(b"160"));
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_replayed_records"
            ),
            160
        );
        restart.finish();
    }
}
