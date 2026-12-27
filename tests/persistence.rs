//! Exercise real RESP2 clients and restart isolated journals on both engines.
use ferrumdb::persistence::{AofConfig, FsyncPolicy, PersistenceConfig, RecoveryPolicy};
use ferrumdb::protocol::Frame;
use ferrumdb::server::{Engine, Phase, Server, ServerConfig, ShutdownHandle, ShutdownOutcome};
use ferrumdb::storage::EvictionPolicy;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "support/persistence.rs"]
mod support;
use support::{Client, LIMIT, Scratch, bulk, metric};
const ENGINES: [Engine; 2] = [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }];

fn journal(fixture: &Scratch, policy: FsyncPolicy) -> AofConfig {
    AofConfig {
        path: fixture.journal(),
        policy,
        recovery: Default::default(),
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
        Client::connect(self.address)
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
        let aof = journal(&tmp, policy);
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
        let recovered_size = metric(&recovered, "aof_current_size");
        assert!(recovered_size > size);
        assert_eq!(metric(&recovered, "ferrumdb_aof_records_written"), 1);
        assert_eq!(metric(&recovered, "ferrumdb_aof_recovery_expirations"), 1);
        assert_eq!(metric(&recovered, "ferrumdb_aof_recovery_records"), 1);
        assert_eq!(
            metric(&recovered, "ferrumdb_aof_replayed_records"),
            metric(&state, "ferrumdb_aof_records_written")
        );
        assert!(!recovered.contains(&aof.path.to_string_lossy().to_string()));
        second.finish();
        assert_eq!(fs::metadata(&aof.path).unwrap().len(), recovered_size);
    }
}

#[test]
fn active_expiration_is_journaled_without_key_access_on_both_engines() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let aof = journal(&tmp, FsyncPolicy::No);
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
        let aof = journal(&tmp, FsyncPolicy::No);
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
        let aof = journal(&tmp, FsyncPolicy::No);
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

#[test]
fn snapshots_restore_explicitly_on_both_engines_and_only_seed_new_journals() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let cfg = config(engine, false);
        let path = tmp.0.join("state.snap");
        let saved = Running::new(
            Server::bind_with_persistence(
                cfg,
                PersistenceConfig {
                    snapshot_file: Some(path.clone()),
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let mut client = saved.client();
        assert!(matches!(
            client.call(&[b"FERRUMDB.COMPACT"]),
            Frame::Error(_)
        ));
        assert!(matches!(client.call(&[b"SAVE", b"path"]), Frame::Error(_)));
        client.ok(&[b"MSET", b"\0\xff", b"\0\r\n\xff", b"empty", b""]);
        client.ok(&[b"SET", b"long", b"retained", b"PX", b"60000"]);
        let due = time_ms() + 350;
        client.ok(&[
            b"SET",
            b"offline",
            b"due",
            b"PXAT",
            due.to_string().as_bytes(),
        ]);
        client.ok(&[b"sAvE"]);
        let snapshot_stats = client.info(b"PERSISTENCE");
        assert_eq!(metric(&snapshot_stats, "ferrumdb_snapshot_count"), 1);
        assert_eq!(
            metric(&snapshot_stats, "ferrumdb_snapshot_last_size_bytes"),
            fs::metadata(&path).unwrap().len()
        );
        let Frame::Integer(prior_ttl) = client.call(&[b"PTTL", b"long"]) else {
            panic!("expected TTL")
        };
        saved.finish();
        wait_until_due(due);

        let snapshot_bytes = fs::read(&path).unwrap();
        let aof = journal(&tmp, FsyncPolicy::No);
        let restore = |aof| PersistenceConfig {
            restore_snapshot: Some(path.clone()),
            aof,
            ..Default::default()
        };
        let recovered = Running::new(Server::bind_with_persistence(cfg, restore(None)).unwrap());
        let mut client = recovered.client();
        assert_eq!(client.call(&[b"GET", b"\0\xff"]), bulk(b"\0\r\n\xff"));
        assert_eq!(client.call(&[b"GET", b"empty"]), bulk(b""));
        client.int(&[b"PTTL", b"offline"], -2);
        let Frame::Integer(ttl) = client.call(&[b"PTTL", b"long"]) else {
            panic!("expected TTL")
        };
        assert!(ttl > 0 && ttl <= prior_ttl);
        assert!(matches!(client.call(&[b"SAVE"]), Frame::Error(_)));
        recovered.finish();
        assert!(!aof.path.exists());

        let seeded =
            Running::new(Server::bind_with_persistence(cfg, restore(Some(aof.clone()))).unwrap());
        let mut client = seeded.client();
        client.int(&[b"PTTL", b"offline"], -2);
        let stats = client.info(b"PERSISTENCE");
        assert_eq!(metric(&stats, "ferrumdb_aof_current_file_records"), 1);
        assert_eq!(metric(&stats, "ferrumdb_aof_sync_count"), 1);
        assert_eq!(metric(&stats, "ferrumdb_aof_unsynced_records"), 0);
        client.ok(&[b"FERRUMDB.COMPACT"]);
        client.ok(&[b"SET", b"after", b"appended"]);
        seeded.finish();
        let original = fs::read(&aof.path).unwrap();
        assert!(
            Server::bind_with_persistence(cfg, restore(Some(aof.clone())))
                .err()
                .unwrap()
                .to_string()
                .contains("new journal path")
        );
        assert_eq!(fs::read(&aof.path).unwrap(), original);
        assert_eq!(fs::read(&path).unwrap(), snapshot_bytes);
        let restart = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
        let mut client = restart.client();
        assert_eq!(client.call(&[b"GET", b"after"]), bulk(b"appended"));
        assert_eq!(client.call(&[b"GET", b"\0\xff"]), bulk(b"\0\r\n\xff"));
        client.int(&[b"PTTL", b"offline"], -2);
        assert_eq!(
            metric(&client.info(b"STATS"), "ferrumdb_expiration_index_entries"),
            1
        );
        restart.finish();

        fs::write(&path, &snapshot_bytes[..snapshot_bytes.len() - 1]).unwrap();
        assert!(Server::bind_with_persistence(cfg, restore(None)).is_err());
    }
}

#[test]
fn compaction_serializes_concurrent_commands_and_everysec_continues_on_both_engines() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let cfg = config(engine, true);
        let aof = journal(&tmp, FsyncPolicy::Everysec);
        let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut control = first.client();
        for _ in 0..64 {
            control.ok(&[b"SET", b"overwritten", b"payload"]);
        }
        let barrier = std::sync::Barrier::new(5);
        let expected = thread::scope(|scope| {
            let workers: Vec<_> = (0..4)
                .map(|id| {
                    let mut worker = first.client();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        for round in 0..24 {
                            assert!(matches!(
                                worker.call(&[b"INCR", b"counter"]),
                                Frame::Integer(_)
                            ));
                            let value = format!("{id}:{round}");
                            worker.ok(&[
                                b"MSET",
                                b"pair-a",
                                value.as_bytes(),
                                b"pair-b",
                                value.as_bytes(),
                            ]);
                        }
                    })
                })
                .collect();
            barrier.wait();
            control.ok(&[b"fErrUmDb.CoMpAcT"]);
            for worker in workers {
                worker.join().unwrap();
            }
            let Frame::Array(pair) = control.call(&[b"MGET", b"pair-a", b"pair-b"]) else {
                panic!("expected batch pair")
            };
            assert_eq!(pair[0], pair[1]);
            Frame::Array(pair)
        });
        let stats = control.info(b"PERSISTENCE");
        assert_eq!(metric(&stats, "ferrumdb_aof_compaction_count"), 1);
        assert!(
            metric(&stats, "ferrumdb_aof_compaction_before_bytes")
                > metric(&stats, "ferrumdb_aof_compaction_after_bytes")
        );
        assert!(Server::bind_with_aof(cfg, aof.clone()).is_err());
        control.ok(&[b"FERRUMDB.COMPACT"]);
        let syncs = metric(&control.info(b"PERSISTENCE"), "ferrumdb_aof_sync_count");
        control.ok(&[b"SET", b"post-compact", b"ok"]);
        control.ok(&[b"SET", b"active-expiry", b"now", b"PX", b"50"]);
        let limit = Instant::now() + LIMIT;
        loop {
            let stats = control.info(b"PERSISTENCE");
            let active = metric(&control.info(b"STATS"), "ferrumdb_active_expirations");
            if metric(&stats, "ferrumdb_aof_sync_count") > syncs
                && active == 1
                && metric(&stats, "ferrumdb_aof_unsynced_records") == 0
            {
                break;
            }
            assert!(
                Instant::now() < limit,
                "post-compaction maintenance stalled"
            );
            thread::sleep(Duration::from_millis(5));
        }
        first.finish();
        let second = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
        let mut client = second.client();
        assert_eq!(client.call(&[b"GET", b"counter"]), bulk(b"96"));
        assert_eq!(client.call(&[b"MGET", b"pair-a", b"pair-b"]), expected);
        assert_eq!(client.call(&[b"GET", b"post-compact"]), bulk(b"ok"));
        client.int(&[b"PTTL", b"active-expiry"], -2);
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_replayed_records"
            ),
            4
        );
        second.finish();
    }
}

fn oom(frame: &Frame) -> bool {
    matches!(frame, Frame::Error(message) if message.starts_with("OOM "))
}

#[test]
fn concurrent_memory_admission_and_atomic_mset_with_aof_on_both_engines() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let aof = journal(&tmp, FsyncPolicy::Always);
        let cfg = ServerConfig {
            maxmemory: 12,
            ..config(engine, false)
        };
        let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let barrier = std::sync::Barrier::new(4);
        let outcomes = thread::scope(|scope| {
            let workers: Vec<_> = (b'a'..=b'd')
                .map(|id| {
                    let mut client = first.client();
                    let barrier = &barrier;
                    scope.spawn(move || {
                        barrier.wait();
                        let reply = client.call(&[b"MSET", &[id, b'0'], b"x", &[id, b'1'], b"y"]);
                        assert!(reply == Frame::SimpleString("OK".into()) || oom(&reply));
                        (id, reply == Frame::SimpleString("OK".into()))
                    })
                })
                .collect();
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut control = first.client();
        assert_eq!(outcomes.iter().filter(|(_, won)| *won).count(), 2);
        assert_eq!(
            metric(&control.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes"),
            12
        );
        assert_eq!(
            metric(&control.info(b"MEMORY"), "ferrumdb_memory_rejections"),
            2
        );
        assert_eq!(
            metric(
                &control.info(b"PERSISTENCE"),
                "ferrumdb_aof_records_written"
            ),
            2
        );
        for (id, won) in &outcomes {
            let reply = control.call(&[b"MGET", &[*id, b'0'], &[*id, b'1']]);
            let values = if *won {
                vec![bulk(b"x"), bulk(b"y")]
            } else {
                vec![Frame::NullBulkString, Frame::NullBulkString]
            };
            assert_eq!(reply, Frame::Array(values));
        }
        let id = outcomes.iter().find(|(_, won)| *won).unwrap().0;
        let (deleted, inserted) = thread::scope(|scope| {
            let mut deleter = first.client();
            let mut setter = first.client();
            let deleted = scope.spawn(move || deleter.call(&[b"DEL", &[id, b'0']]));
            let inserted = scope.spawn(move || setter.call(&[b"SET", b"z", b"12"]));
            (deleted.join().unwrap(), inserted.join().unwrap())
        });
        assert_eq!(deleted, Frame::Integer(1));
        let inserted_ok = inserted == Frame::SimpleString("OK".into());
        assert!(inserted_ok || oom(&inserted));
        let used = if inserted_ok { 12 } else { 9 };
        assert_eq!(
            metric(&control.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes"),
            used
        );
        drop(control);
        first.finish();
        let restart = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
        let mut client = restart.client();
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes"),
            used
        );
        assert_eq!(client.call(&[b"GET", &[id, b'0']]), Frame::NullBulkString);
        assert_eq!(
            client.call(&[b"GET", b"z"]),
            if inserted_ok {
                bulk(b"12")
            } else {
                Frame::NullBulkString
            }
        );
        restart.finish();
    }
}

#[test]
fn pressure_expiration_is_journaled_even_when_the_client_write_is_rejected() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let aof = journal(&tmp, FsyncPolicy::Always);
        let cfg = ServerConfig {
            maxmemory: 12,
            ..config(engine, false)
        };
        let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut client = first.client();
        client.ok(&[b"SET", b"keep", b"x"]);
        let deadline = time_ms() + 550;
        client.ok(&[
            b"SET",
            b"due",
            b"1234",
            b"PXAT",
            deadline.to_string().as_bytes(),
        ]);
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes"),
            12
        );
        wait_until_due(deadline);
        assert!(oom(&client.call(&[
            b"MSET",
            b"keep",
            b"y",
            b"new",
            b"123456789"
        ])));
        assert_eq!(
            metric(&client.info(b"PERSISTENCE"), "ferrumdb_aof_records_written"),
            3
        );
        assert_eq!(
            metric(
                &client.info(b"STATS"),
                "ferrumdb_memory_pressure_expirations"
            ),
            1
        );
        assert_eq!(client.call(&[b"GET", b"keep"]), bulk(b"x"));
        assert_eq!(client.call(&[b"GET", b"new"]), Frame::NullBulkString);
        client.ok(&[b"SET", b"new", b"1234"]);
        first.finish();
        let restart = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
        let mut client = restart.client();
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_replayed_records"
            ),
            4
        );
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_recovery_expirations"
            ),
            0
        );
        assert_eq!(client.call(&[b"GET", b"due"]), Frame::NullBulkString);
        assert_eq!(client.call(&[b"GET", b"keep"]), bulk(b"x"));
        assert_eq!(client.call(&[b"GET", b"new"]), bulk(b"1234"));
        restart.finish();
    }
}

#[test]
fn over_budget_recovery_preserves_data_across_journal_snapshot_and_compaction() {
    for engine in ENGINES {
        let tmp = Scratch::new();
        let aof = journal(&tmp, FsyncPolicy::Always);
        let initial = config(engine, false);
        let first = Running::new(Server::bind_with_aof(initial, aof.clone()).unwrap());
        let mut client = first.client();
        client.ok(&[b"SET", b"binary", b"\0\xff\r\n"]);
        client.ok(&[b"SET", b"x", b"1234"]);
        first.finish();
        let cfg = ServerConfig {
            maxmemory: 10,
            ..initial
        };
        let snapshot = tmp.0.join("over.snap");
        let second = Running::new(
            Server::bind_with_persistence(
                cfg,
                PersistenceConfig {
                    aof: Some(aof.clone()),
                    snapshot_file: Some(snapshot.clone()),
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let mut client = second.client();
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_memory_over_budget"),
            1
        );
        assert_eq!(client.call(&[b"GET", b"binary"]), bulk(b"\0\xff\r\n"));
        assert!(oom(&client.call(&[b"SET", b"x", b"12345"])));
        client.ok(&[b"SET", b"x", b"1234"]);
        client.ok(&[b"SAVE"]);
        client.ok(&[b"FERRUMDB.COMPACT"]);
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes"),
            15
        );
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_current_file_records"
            ),
            1
        );
        client.int(&[b"DEL", b"x"], 1);
        second.finish();
        let restored = Running::new(
            Server::bind_with_persistence(
                cfg,
                PersistenceConfig {
                    restore_snapshot: Some(snapshot),
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let mut client = restored.client();
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes"),
            15
        );
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_memory_over_budget"),
            1
        );
        assert_eq!(client.call(&[b"GET", b"x"]), bulk(b"1234"));
        client.int(&[b"DEL", b"x"], 1);
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_memory_over_budget"),
            0
        );
        restored.finish();
        let reopened = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
        let mut client = reopened.client();
        assert_eq!(
            metric(&client.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes"),
            10
        );
        assert_eq!(client.call(&[b"GET", b"binary"]), bulk(b"\0\xff\r\n"));
        reopened.finish();
    }
}

#[test]
fn snapshot_destination_cannot_replace_active_journal_or_lock_through_aliases() {
    let tmp = Scratch::new();
    let aof = journal(&tmp, FsyncPolicy::Always);
    let cfg = config(Engine::Mutex, false);
    let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
    first.client().ok(&[b"SET", b"kept", b"value"]);
    first.finish();
    let lock = tmp.0.join("restart.aof.ferrumdb-lock");
    let journal_alias = tmp.0.join("data-link.snap");
    let lock_alias = tmp.0.join("lock-link.snap");
    fs::hard_link(&aof.path, &journal_alias).unwrap();
    fs::hard_link(&lock, &lock_alias).unwrap();
    let mut destinations = vec![
        aof.path.clone(),
        lock.clone(),
        tmp.0.join(".").join("restart.aof"),
        journal_alias,
        lock_alias,
    ];
    #[cfg(windows)]
    destinations.push(tmp.0.join("RESTART.AOF"));
    #[cfg(unix)]
    {
        let symlink = tmp.0.join("file-symlink.snap");
        std::os::unix::fs::symlink(aof.path.canonicalize().unwrap(), &symlink).unwrap();
        destinations.push(symlink);
    }
    let original = fs::read(&aof.path).unwrap();
    let artifacts = fs::read_dir(&tmp.0).unwrap().count();
    for destination in destinations {
        let server = Running::new(
            Server::bind_with_persistence(
                cfg,
                PersistenceConfig {
                    aof: Some(aof.clone()),
                    snapshot_file: Some(destination),
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let mut client = server.client();
        assert!(matches!(client.call(&[b"SAVE"]), Frame::Error(_)));
        assert_eq!(client.call(&[b"GET", b"kept"]), bulk(b"value"));
        server.finish();
        assert_eq!(fs::read(&aof.path).unwrap(), original);
        assert!(fs::read(&lock).unwrap().is_empty());
        assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), artifacts);
    }
}

fn evicting(engine: Engine, maxmemory: usize, policy: EvictionPolicy) -> ServerConfig {
    ServerConfig {
        maxmemory,
        maxmemory_policy: policy,
        ..config(engine, false)
    }
}

#[test]
fn evicted_keys_stay_gone_after_replay_compaction_and_snapshot_restore() {
    for engine in ENGINES {
        for policy in [
            EvictionPolicy::AllKeysLru,
            EvictionPolicy::AllKeysLfu,
            EvictionPolicy::VolatileTtl,
        ] {
            let tmp = Scratch::new();
            let aof = journal(&tmp, FsyncPolicy::Always);
            let snapshot = tmp.0.join("evicted.snap");
            let persistence = PersistenceConfig {
                aof: Some(aof.clone()),
                snapshot_file: Some(snapshot.clone()),
                ..Default::default()
            };
            let cfg = evicting(engine, 9, policy);
            // The binary key is the first victim under every policy.
            let gone = b"\0\xff\r";
            let all: [&[u8]; 6] = [b"MGET", gone, b"b", b"c", b"d", b"e"];
            let expected = Frame::Array(vec![
                Frame::NullBulkString,
                bulk(b"2"),
                bulk(b"3"),
                bulk(b"4"),
                bulk(b"5"),
            ]);
            let first =
                Running::new(Server::bind_with_persistence(cfg, persistence.clone()).unwrap());
            let mut client = first.client();
            client.ok(&[b"SET", gone, b"\n", b"EX", b"1000"]);
            client.ok(&[b"SET", b"b", b"2", b"EX", b"2000"]);
            client.ok(&[b"MSET", b"c", b"3"]);
            client.ok(&[b"SET", b"d", b"4"]);

            client.ok(&[b"SET", b"e", b"5"]);
            let stats = client.info(b"STATS");
            assert_eq!(metric(&stats, "evicted_keys"), 1);
            assert_eq!(metric(&stats, "expired_keys"), 0);
            assert_eq!(metric(&stats, "ferrumdb_successful_deletions"), 0);
            assert_eq!(client.call(&all), expected);
            first.finish();

            let second = Running::new(Server::bind_with_persistence(cfg, persistence).unwrap());
            let mut client = second.client();
            assert_eq!(client.call(&all), expected);
            client.int(&[b"PTTL", gone], -2);
            let stats = client.info(b"STATS");
            assert_eq!(metric(&stats, "evicted_keys"), 0);
            assert_eq!(metric(&stats, "ferrumdb_expiration_index_entries"), 1);
            let indexed = if policy == EvictionPolicy::VolatileTtl {
                0
            } else {
                4
            };
            assert_eq!(metric(&stats, "ferrumdb_eviction_index_entries"), indexed);
            client.ok(&[b"SAVE"]);
            client.ok(&[b"FERRUMDB.COMPACT"]);
            second.finish();

            for persistence in [
                PersistenceConfig {
                    aof: Some(aof),
                    ..Default::default()
                },
                PersistenceConfig {
                    restore_snapshot: Some(snapshot),
                    ..Default::default()
                },
            ] {
                let restored =
                    Running::new(Server::bind_with_persistence(cfg, persistence).unwrap());
                let mut client = restored.client();
                assert_eq!(client.call(&all), expected);
                client.int(&[b"DBSIZE"], 4);
                restored.finish();
            }
        }
    }
}

#[test]
fn a_torn_eviction_frame_recovers_neither_the_eviction_nor_the_write() {
    let tmp = Scratch::new();
    let mut aof = journal(&tmp, FsyncPolicy::Always);
    let cfg = evicting(Engine::Mutex, 4, EvictionPolicy::AllKeysLru);
    let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
    let mut client = first.client();
    client.ok(&[b"MSET", b"a", b"1", b"b", b"2"]);
    let intact = metric(&client.info(b"PERSISTENCE"), "aof_current_size") as usize;
    client.ok(&[b"MSET", b"c", b"3", b"d", b"4"]);
    client.int(&[b"DBSIZE"], 2);
    first.finish();
    let wire = fs::read(&aof.path).unwrap();
    assert!(wire.len() > intact);
    aof.recovery = RecoveryPolicy::TruncateTail;
    for length in intact..=wire.len() {
        fs::write(&aof.path, &wire[..length]).unwrap();
        let server = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
        let mut client = server.client();
        let reply = client.call(&[b"MGET", b"a", b"b", b"c", b"d"]);
        let expected = if length == wire.len() {
            vec![
                Frame::NullBulkString,
                Frame::NullBulkString,
                bulk(b"3"),
                bulk(b"4"),
            ]
        } else {
            vec![
                bulk(b"1"),
                bulk(b"2"),
                Frame::NullBulkString,
                Frame::NullBulkString,
            ]
        };
        assert_eq!(reply, Frame::Array(expected), "journal cut at {length}");
        server.finish();
    }
}

#[test]
fn concurrent_writers_stay_within_budget_and_recover_the_same_survivors() {
    const CLIENTS: u8 = 6;
    const ROUNDS: u8 = 60;
    const BUDGET: usize = 240;
    for engine in ENGINES {
        for policy in [
            EvictionPolicy::AllKeysLru,
            EvictionPolicy::AllKeysLfu,
            EvictionPolicy::VolatileTtl,
        ] {
            let tmp = Scratch::new();
            let aof = journal(&tmp, FsyncPolicy::No);
            let cfg = evicting(engine, BUDGET, policy);
            let first = Running::new(Server::bind_with_aof(cfg, aof.clone()).unwrap());
            let barrier = std::sync::Barrier::new(CLIENTS.into());
            thread::scope(|scope| {
                for id in 0..CLIENTS {
                    let (address, barrier) = (first.address, &barrier);
                    scope.spawn(move || {
                        let mut client = Client::connect(address);
                        barrier.wait();
                        for round in 0..ROUNDS {
                            // Unique keys, so inserts = survivors + evictions.
                            let deadline = (1000 + u32::from(round)).to_string();
                            client.ok(&[b"SET", &[id, round], b"12", b"EX", deadline.as_bytes()]);
                            // An MSET pair is written as one unit. Either key
                            // may be evicted later, but values never mix.
                            client.ok(&[b"MSET", b"left", &[id, round], b"right", &[id, round]]);
                            let Frame::Array(pair) = client.call(&[b"MGET", b"left", b"right"])
                            else {
                                panic!("expected array")
                            };
                            if !pair.contains(&Frame::NullBulkString) {
                                assert_eq!(pair[0], pair[1]);
                            }
                            let used =
                                metric(&client.info(b"MEMORY"), "ferrumdb_accounted_memory_bytes");
                            assert!(used as usize <= BUDGET);
                        }
                    });
                }
            });
            let mut client = first.client();
            client.int(&[b"DEL", b"left", b"right", b"missing"], 2);
            let stats = client.info(b"STATS");
            let Frame::Integer(survivors) = client.call(&[b"DBSIZE"]) else {
                panic!("expected DBSIZE")
            };
            let inserts = u64::from(CLIENTS) * u64::from(ROUNDS);
            // The shared pair is always the freshest, so it is never evicted
            // by LRU or by a policy that considers only volatile keys.
            if policy != EvictionPolicy::AllKeysLfu {
                assert_eq!(metric(&stats, "evicted_keys") + survivors as u64, inserts);
            }
            assert!(metric(&stats, "evicted_keys") > 0);
            assert_eq!(metric(&stats, "expired_keys"), 0);
            assert_eq!(metric(&stats, "ferrumdb_memory_rejections"), 0);
            let ids: Vec<_> = (0..CLIENTS)
                .flat_map(|id| (0..ROUNDS).map(move |round| [id, round]))
                .collect();
            let mut read = vec![b"MGET".as_slice()];
            read.extend(ids.iter().map(<[u8; 2]>::as_slice));
            let before = client.call(&read);
            first.finish();
            let restart = Running::new(Server::bind_with_aof(cfg, aof).unwrap());
            let mut client = restart.client();
            assert_eq!(client.call(&read), before);
            client.int(&[b"DBSIZE"], survivors);
            restart.finish();
        }
    }
}
