//! Independent worker sessions use the normal mutex and owner dispatch paths.
use super::*;
use crate::storage::{Value, expiration::Expiry};
use std::sync::{Barrier, atomic::Ordering::Relaxed};

fn send(worker: &mut Worker, args: &[&[u8]]) -> Frame {
    let request = Frame::Array(args.iter().map(|v| Frame::BulkString(v.to_vec())).collect());
    worker
        .execute(
            request,
            #[cfg(feature = "lock-metrics")]
            &mut metrics::WorkerTimings::new(0),
        )
        .unwrap()
}

#[test]
fn timed_set_nx_publishes_the_winning_value_and_deadline_together() {
    for engine in [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }] {
        let mut state = ServerState::new(ShutdownHandle::new(8));
        let clock = state.store.manual_clock(100, 0);
        let db = Database::with_state(engine, state).unwrap();
        let mut observer = db.worker().unwrap();
        assert_eq!(
            send(&mut observer, &[b"SET", b"k", b"old", b"PX", b"3"]),
            Frame::SimpleString("OK".into())
        );
        clock.store(103, Relaxed);
        let barrier = Barrier::new(4);
        let sessions: Vec<_> = (1..=4).map(|id| (id, db.worker().unwrap())).collect();
        let winners = thread::scope(|scope| {
            let jobs: Vec<_> = sessions
                .into_iter()
                .map(|(id, mut worker)| {
                    let barrier = &barrier;
                    scope.spawn(move || {
                        let bytes = [b'0' + id];
                        barrier.wait();
                        match send(&mut worker, &[b"SET", b"k", &bytes, b"NX", b"PX", &bytes]) {
                            Frame::SimpleString(reply) if reply == "OK" => Some(id),
                            Frame::NullBulkString => None,
                            reply => panic!("unexpected SET reply {reply:?}"),
                        }
                    })
                })
                .collect();
            jobs.into_iter()
                .filter_map(|job| job.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(winners.len(), 1);
        let winner = winners[0];
        assert_eq!(
            send(&mut observer, &[b"GET", b"k"]),
            Frame::BulkString(vec![b'0' + winner])
        );
        assert_eq!(
            send(&mut observer, &[b"PTTL", b"k"]),
            Frame::Integer(i64::from(winner))
        );
        clock.store(103 + u64::from(winner), Relaxed);
        assert_eq!(send(&mut observer, &[b"GET", b"k"]), Frame::NullBulkString);
        let Frame::BulkString(info) = send(&mut observer, &[b"INFO", b"STATS"]) else {
            panic!("expected INFO");
        };
        let info = String::from_utf8(info).unwrap();
        assert!(info.lines().any(|line| line == "expired_keys:2"));
        assert!(
            info.lines()
                .any(|line| line == "ferrumdb_lazy_expirations:2")
        );
        assert!(
            info.lines()
                .any(|line| line == "ferrumdb_rejected_conditional_writes:3")
        );
        drop(observer);
        db.finish().unwrap();
    }
}

#[test]
fn public_expiration_commands_are_atomic_across_sessions() {
    for engine in [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }] {
        let mut state = ServerState::new(ShutdownHandle::new(8));
        let clock = state.store.manual_clock(100, 0);
        let db = Database::with_state(engine, state).unwrap();
        let mut observer = db.worker().unwrap();
        assert_eq!(
            send(&mut observer, &[b"SET", b"k", b"v"]),
            Frame::SimpleString("OK".into())
        );

        for args in [
            &[b"PEXPIRE".as_slice(), b"k", b"10", b"NX"][..],
            &[b"PERSIST", b"k"],
            &[b"EXPIRE", b"k", b"1", b"NX"],
        ] {
            let sessions: Vec<_> = (0..4).map(|_| db.worker().unwrap()).collect();
            let barrier = Barrier::new(sessions.len());
            let mut results = thread::scope(|scope| {
                let jobs: Vec<_> = sessions
                    .into_iter()
                    .map(|mut worker| {
                        let barrier = &barrier;
                        scope.spawn(move || {
                            barrier.wait();
                            let Frame::Integer(applied) = send(&mut worker, args) else {
                                panic!("expected a conditional integer reply");
                            };
                            applied
                        })
                    })
                    .collect();
                jobs.into_iter()
                    .map(|job| job.join().unwrap())
                    .collect::<Vec<_>>()
            });
            results.sort_unstable();
            assert_eq!(results, [0, 0, 0, 1]);
        }

        assert_eq!(send(&mut observer, &[b"PTTL", b"k"]), Frame::Integer(1000));
        clock.store(1100, Relaxed);
        assert_eq!(send(&mut observer, &[b"PTTL", b"k"]), Frame::Integer(-2));
        assert_eq!(send(&mut observer, &[b"PERSIST", b"k"]), Frame::Integer(0));
        let Frame::BulkString(info) = send(&mut observer, &[b"INFO", b"STATS"]) else {
            panic!("expected INFO");
        };
        let info = String::from_utf8(info).unwrap();
        assert!(info.lines().any(|line| line == "expired_keys:1"));
        assert!(
            info.lines()
                .any(|line| line == "ferrumdb_lazy_expirations:1")
        );
        drop(observer);
        db.finish().unwrap();
    }
}

#[test]
fn both_engines_serialize_expiry_and_conditional_writes_across_sessions() {
    for engine in [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }] {
        let mut state = ServerState::new(ShutdownHandle::new(8));
        let clock = state.store.manual_clock(0, 0);
        for key in [b"nx".as_slice(), b"n", b"a", b"b"] {
            state
                .store
                .set(key.to_vec(), Value::String(b"100".to_vec()));
            state.store.set_expiry(key, Expiry::At(10)).unwrap();
        }
        let db = Database::with_state(engine, state).unwrap();
        let mut observer = db.worker().unwrap();
        let bulk = |bytes: &[u8]| Frame::BulkString(bytes.to_vec());
        assert_eq!(send(&mut observer, &[b"GET", b"nx"]), bulk(b"100"));
        clock.store(10, Relaxed);

        let barrier = Barrier::new(6);
        let mut winners = Vec::new();
        let mut increments = Vec::new();
        thread::scope(|scope| {
            let mut jobs = Vec::new();
            for id in 0..6u8 {
                let mut client = db.worker().unwrap();
                let gate = &barrier;
                jobs.push(scope.spawn(move || {
                    gate.wait();
                    let nx = send(&mut client, &[b"SET", b"nx", &[id], b"NX"]);
                    let n = send(&mut client, &[b"INCR", b"n"]);
                    (id, nx, n)
                }));
            }
            for job in jobs {
                let (id, nx, n) = job.join().unwrap();
                if nx == Frame::SimpleString("OK".into()) {
                    winners.push(id);
                } else {
                    assert_eq!(nx, Frame::NullBulkString);
                }
                let Frame::Integer(n) = n else {
                    panic!("expected INCR result")
                };
                increments.push(n);
            }
        });
        assert_eq!(winners.len(), 1);
        increments.sort_unstable();
        assert_eq!(increments, [1, 2, 3, 4, 5, 6]);
        assert_eq!(
            send(&mut observer, &[b"MGET", b"a", b"nx", b"b", b"n", b"a"]),
            Frame::Array(vec![
                Frame::NullBulkString,
                bulk(&winners),
                Frame::NullBulkString,
                bulk(b"6"),
                Frame::NullBulkString
            ])
        );
        let Frame::BulkString(info) = send(&mut observer, &[b"INFO"]) else {
            panic!("expected INFO")
        };
        let info = String::from_utf8(info).unwrap();
        for line in [
            "expired_keys:4",
            "ferrumdb_lazy_expirations:4",
            "ferrumdb_volatile_keys:0",
            "ferrumdb_rejected_conditional_writes:5",
            "ferrumdb_successful_deletions:0",
            "db0:keys=2,expires=0,avg_ttl=0",
        ] {
            assert!(info.lines().any(|s| s == line), "{info}");
        }
        drop(observer);
        db.finish().unwrap();
    }
}
