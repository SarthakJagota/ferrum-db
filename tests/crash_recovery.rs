//! Exercise process termination and restart with isolated journals.
#[path = "support/persistence.rs"]
mod support;

use ferrumdb::protocol::Frame;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::SocketAddr;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use support::{Client, LIMIT, Scratch, bulk, metric};

const ENGINES: [&str; 2] = ["mutex", "dedicated"];

struct Process(Child);

impl Process {
    fn wait(&mut self) -> ExitStatus {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(status) = self.0.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "server did not exit");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn kill(mut self) {
        self.0.kill().unwrap();
        assert!(!self.wait().success());
    }

    fn shutdown(mut self) {
        writeln!(self.0.stdin.take().unwrap(), "shutdown").unwrap();
        assert!(self.wait().success());
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn start(
    fixture: &Scratch,
    engine: &str,
    policy: &str,
    recovery: &str,
    active_expiry: bool,
) -> Result<(Process, SocketAddr), String> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ferrumdb"));
    command.args([
        "--port",
        "0",
        "--engine",
        engine,
        "--interactive",
        "--appendonly",
        "yes",
        "--appendfsync",
        policy,
        "--aof-recovery",
        recovery,
        "--aof-file",
        "restart.aof",
        "--expiry-interval-ms",
        if active_expiry { "20" } else { "0" },
    ]);
    if engine == "dedicated" {
        command.args(["--queue-capacity", "1"]);
    }
    let mut process = Process(
        command
            .current_dir(&fixture.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let stdout = process.0.stdout.take().unwrap();
    let (send, receive) = mpsc::sync_channel(1);
    let monitor = thread::spawn(move || {
        let mut stdout = BufReader::new(stdout);
        let address = (&mut stdout)
            .lines()
            .take(2)
            .map_while(Result::ok)
            .find_map(|line| line.strip_prefix("Listening on ")?.parse().ok());
        let _ = send.send(address);
        stdout.into_inner()
    });
    let started = receive.recv_timeout(LIMIT);
    if started.is_err() {
        drop(process);
        monitor.join().unwrap();
        return Err("server did not report startup within deadline".into());
    }
    process.0.stdout = Some(monitor.join().unwrap());
    match started.unwrap() {
        Some(address) => Ok((process, address)),
        None => {
            assert!(!process.wait().success(), "server exited without listening");
            let mut error = String::new();
            process
                .0
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut error)
                .unwrap();
            Err(error)
        }
    }
}

fn check_pair(client: &mut Client, exact: bool) {
    let result = client.call(&[b"MGET", b"left", b"right"]);
    let full = Frame::Array(vec![bulk(b"one"), bulk(b"two")]);
    let absent = Frame::Array(vec![Frame::NullBulkString, Frame::NullBulkString]);
    assert!(result == full || (!exact && result == absent), "{result:?}");
}

#[test]
fn acknowledged_work_survives_process_termination_and_replay_is_ordered() {
    for engine in ENGINES {
        for policy in ["always", "everysec", "no"] {
            let fixture = Scratch::new();
            let sync_before_ack = policy == "always";
            let (first, addr) = start(&fixture, engine, policy, "strict", false).unwrap();
            let mut client = Client::connect(addr);
            client.ok(&[b"MSET", b"left", b"one", b"right", b"two"]);
            client.ok(&[b"SET", b"future", b"ttl"]);
            client.int(&[b"PEXPIRE", b"future", b"600000"], 1);
            client.ok(&[b"SET", b"append", b""]);
            let workers = thread::scope(|scope| {
                let workers: Vec<_> = (b'a'..=b'd')
                    .map(|tag| {
                        scope.spawn(move || {
                            let mut client = Client::connect(addr);
                            let won = match client.call(&[b"SET", b"winner", &[tag], b"NX"]) {
                                Frame::SimpleString(reply) if reply == "OK" => Some(tag),
                                Frame::NullBulkString => None,
                                reply => panic!("{reply:?}"),
                            };
                            client.call(&[b"PEXPIRE", b"future", b"120000", b"LT"]);
                            let mut increments = Vec::new();
                            for _ in 0..16 {
                                let Frame::Integer(number) = client.call(&[b"INCR", b"counter"])
                                else {
                                    panic!("expected increment reply");
                                };
                                increments.push(number);
                                assert!(matches!(
                                    client.call(&[b"APPEND", b"append", &[tag]]),
                                    Frame::Integer(_)
                                ));
                            }
                            (won, increments)
                        })
                    })
                    .collect();
                workers
                    .into_iter()
                    .map(|worker| worker.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let winners: Vec<_> = workers.iter().filter_map(|(winner, _)| *winner).collect();
            let mut increments: Vec<_> =
                workers.into_iter().flat_map(|(_, values)| values).collect();
            assert_eq!(winners.len(), 1);
            increments.sort_unstable();
            assert_eq!(increments, (1..=64).collect::<Vec<_>>());
            let appended = client.call(&[b"GET", b"append"]);
            let Frame::BulkString(complete_append) = &appended else {
                panic!("{appended:?}")
            };
            assert_eq!(complete_append.len(), 64);
            for tag in b'a'..=b'd' {
                assert_eq!(
                    complete_append.iter().filter(|byte| **byte == tag).count(),
                    16
                );
            }
            let pre_crash = client.info(b"PERSISTENCE");
            let last_record = metric(&pre_crash, "ferrumdb_aof_records_written");
            let before_ttl = client.call(&[b"PTTL", b"future"]);
            first.kill();
            drop(client);

            let (second, addr) = start(&fixture, engine, policy, "truncate-tail", false).unwrap();
            let mut client = Client::connect(addr);
            check_pair(&mut client, sync_before_ack);
            let info = client.info(b"PERSISTENCE");
            let replayed = metric(&info, "ferrumdb_aof_replayed_records");
            let winner = client.call(&[b"GET", b"winner"]);
            let counter = client.call(&[b"GET", b"counter"]);
            let appended = client.call(&[b"GET", b"append"]);
            let ttl = client.call(&[b"PTTL", b"future"]);
            if sync_before_ack {
                assert_eq!(replayed, last_record);
                assert_eq!(metric(&info, "ferrumdb_aof_repaired_bytes"), 0);
                assert_eq!(counter, bulk(b"64"));
                assert_eq!(appended, bulk(complete_append));
                assert_eq!(winner, bulk(&winners));
                let (Frame::Integer(before), Frame::Integer(after)) = (before_ttl, ttl) else {
                    panic!("expected TTLs");
                };
                assert!(after > 0 && after <= before && before <= 120_000);
            } else {
                assert!(replayed <= last_record);
                match counter {
                    Frame::NullBulkString => {}
                    Frame::BulkString(bytes) => {
                        let number = str::from_utf8(&bytes).unwrap().parse::<i64>().unwrap();
                        assert!((1..=64).contains(&number));
                    }
                    reply => panic!("{reply:?}"),
                }
                match appended {
                    Frame::NullBulkString => {}
                    Frame::BulkString(bytes) => assert!(complete_append.starts_with(&bytes)),
                    reply => panic!("{reply:?}"),
                }
                assert!(winner == Frame::NullBulkString || winner == bulk(&winners));
                assert!(
                    matches!(ttl, Frame::Integer(n) if n == -2 || n == -1 || (1..=600_000).contains(&n))
                );
            }
            client.ok(&[b"SET", b"cycle", b"two"]);
            second.kill();
            drop(client);
            let (third, addr) = start(&fixture, engine, policy, "truncate-tail", false).unwrap();
            let mut client = Client::connect(addr);
            let cycle = client.call(&[b"GET", b"cycle"]);
            assert!(cycle == bulk(b"two") || (!sync_before_ack && cycle == Frame::NullBulkString));
            check_pair(&mut client, sync_before_ack);
            drop(client);
            third.shutdown();
        }
    }
}

#[test]
fn strict_checks_and_tail_repair_are_enforced_across_processes() {
    for engine in ENGINES {
        let fixture = Scratch::new();
        let path = fixture.journal();
        let (first, addr) = start(&fixture, engine, "always", "strict", false).unwrap();
        let mut client = Client::connect(addr);
        client.ok(&[b"SET", b"prefix", b"preserved"]);
        client.ok(&[b"MSET", b"left", b"one", b"right", b"two"]);
        assert!(
            start(&fixture, engine, "always", "truncate-tail", false)
                .err()
                .unwrap()
                .contains("lock")
        );
        first.kill();
        drop(client);

        let mut complete = fs::read(&path).unwrap();
        let shortened = complete[..complete.len() - 2].to_vec();
        *complete.last_mut().unwrap() ^= 1;
        fs::write(&path, &complete).unwrap();
        for recovery in ["strict", "truncate-tail"] {
            let error = start(&fixture, engine, "always", recovery, false)
                .err()
                .unwrap();
            assert!(error.contains("checksum"), "{error}");
            assert_eq!(fs::read(&path).unwrap(), complete);
        }
        assert!(!fixture.0.join("restart.aof.tail-backup").exists());
        fs::write(&path, &shortened).unwrap();
        let error = start(&fixture, engine, "always", "strict", false)
            .err()
            .unwrap();
        assert!(error.contains("truncated"), "{error}");

        let (repaired, addr) = start(&fixture, engine, "everysec", "truncate-tail", false).unwrap();
        let mut client = Client::connect(addr);
        let info = client.info(b"PERSISTENCE");
        assert_eq!(metric(&info, "ferrumdb_aof_replayed_records"), 1);
        assert!(metric(&info, "ferrumdb_aof_repaired_bytes") > 2);
        assert_eq!(
            fs::read(fixture.0.join("restart.aof.tail-backup")).unwrap(),
            shortened
        );
        assert_eq!(client.call(&[b"GET", b"prefix"]), bulk(b"preserved"));
        assert_eq!(
            client.call(&[b"MGET", b"left", b"right"]),
            Frame::Array(vec![Frame::NullBulkString, Frame::NullBulkString])
        );
        client.ok(&[b"SET", b"new", b"append after repair"]);
        drop(client);
        repaired.shutdown();

        let (again, addr) = start(&fixture, engine, "always", "strict", false).unwrap();
        let mut client = Client::connect(addr);
        assert_eq!(client.call(&[b"GET", b"new"]), bulk(b"append after repair"));
        let info = client.info(b"PERSISTENCE");
        assert_eq!(metric(&info, "ferrumdb_aof_repaired_bytes"), 0);
        assert_eq!(metric(&info, "ferrumdb_aof_replayed_records"), 2);
        drop(client);
        again.shutdown();
    }
}

#[test]
fn everysec_sync_progresses_during_traffic_and_graceful_shutdown() {
    for engine in ENGINES {
        let fixture = Scratch::new();
        let (first, addr) = start(&fixture, engine, "everysec", "strict", true).unwrap();
        let mut client = Client::connect(addr);
        client.ok(&[b"SET", b"short-lived", b"ttl", b"PX", b"50"]);
        let end = Instant::now() + LIMIT;
        let mut increments = 0;
        loop {
            increments += 1;
            client.int(&[b"INCR", b"ticks"], increments);
            if increments % 20 == 0
                && metric(&client.info(b"PERSISTENCE"), "ferrumdb_aof_sync_count") >= 2
            {
                break;
            }
            assert!(
                Instant::now() < end,
                "everysec stalled under sustained writes"
            );
        }
        assert_eq!(
            metric(&client.info(b"STATS"), "ferrumdb_active_expirations"),
            1
        );
        // Stop while new records may still be dirty. Final sync must finish
        // before the process can report successful shutdown.
        client.ok(&[b"SET", b"final", b"write"]);
        drop(client);
        first.shutdown();
        let (second, addr) = start(&fixture, engine, "always", "strict", false).unwrap();
        let mut client = Client::connect(addr);
        assert_eq!(client.call(&[b"GET", b"final"]), bulk(b"write"));
        client.int(&[b"PTTL", b"short-lived"], -2);
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_replayed_records"
            ),
            increments as u64 + 3,
        );
        drop(client);
        second.shutdown();
    }
}

#[test]
fn process_kill_after_compaction_and_append_recovers_acknowledged_batches_on_both_engines() {
    for engine in ENGINES {
        let fixture = Scratch::new();
        let (first, addr) = start(&fixture, engine, "always", "strict", false).unwrap();
        let mut client = Client::connect(addr);
        for _ in 0..12 {
            client.ok(&[b"MSET", b"left", b"one", b"right", b"two"]);
        }
        client.ok(&[b"FERRUMDB.COMPACT"]);
        let stats = client.info(b"PERSISTENCE");
        assert_eq!(metric(&stats, "ferrumdb_aof_current_file_records"), 1);
        assert!(
            metric(&stats, "ferrumdb_aof_compaction_after_bytes")
                < metric(&stats, "ferrumdb_aof_compaction_before_bytes")
        );
        client.ok(&[b"MSET", b"post-a", b"\0\xff", b"post-b", b""]);
        first.kill();
        drop(client);

        let (second, addr) = start(&fixture, engine, "always", "strict", false).unwrap();
        let mut client = Client::connect(addr);
        check_pair(&mut client, true);
        assert_eq!(
            client.call(&[b"MGET", b"post-a", b"post-b"]),
            Frame::Array(vec![bulk(b"\0\xff"), bulk(b"")])
        );
        assert_eq!(
            metric(
                &client.info(b"PERSISTENCE"),
                "ferrumdb_aof_replayed_records"
            ),
            2
        );
        second.kill();
        drop(client);

        let (again, addr) = start(&fixture, engine, "always", "strict", false).unwrap();
        let mut client = Client::connect(addr);
        check_pair(&mut client, true);
        assert_eq!(client.call(&[b"GET", b"post-a"]), bulk(b"\0\xff"));
        drop(client);
        again.shutdown();
    }
}
