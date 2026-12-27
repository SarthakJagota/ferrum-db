use super::*;
use crate::persistence::Aof;
use crate::storage::EvictionPolicy;

#[test]
fn failed_append_stops_both_engines_before_another_command_can_observe_state() {
    for engine in [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }] {
        let handle = ShutdownHandle::new(4);
        let mut state = ServerState::new(handle.clone());
        // Reuse an existing file opened read-only. Even an incorrect write
        // attempt cannot modify this fixture.
        state.aof = Some(Aof::read_only_for_test(
            std::fs::File::open("Cargo.toml").unwrap(),
        ));
        let db = Database::with_state(engine, state).unwrap();
        let mut first = db.worker().unwrap();
        let mut queued = db.worker().unwrap();
        let send = |worker: &mut Worker, parts: &[&[u8]]| {
            worker
                .execute(
                    Frame::Array(
                        parts
                            .iter()
                            .map(|p| Frame::BulkString(p.to_vec()))
                            .collect(),
                    ),
                    #[cfg(feature = "lock-metrics")]
                    &mut metrics::WorkerTimings::new(0),
                )
                .unwrap()
        };
        assert_eq!(
            send(&mut first, &[b"SET", b"key", b"unpublished"]),
            aof_error()
        );
        assert!(handle.draining());
        assert_eq!(send(&mut queued, &[b"GET", b"key"]), aof_error());
        assert_eq!(
            send(&mut queued, &[b"SET", b"other", b"blocked"]),
            aof_error()
        );
        drop(queued);
        drop(first);
        assert!(db.finish().unwrap_err().to_string().contains("append AOF"));
    }
}

struct JournalFixture(AofConfig);

impl JournalFixture {
    fn new(policy: FsyncPolicy) -> Self {
        use std::sync::atomic::AtomicUsize;
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = loop {
            let path = std::env::temp_dir().join(format!(
                "ferrumdb-server-aof-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Relaxed),
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        };
        Self(AofConfig {
            path: directory.join("test.aof"),
            policy,
            recovery: Default::default(),
        })
    }
}

impl Drop for JournalFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.path.parent().unwrap());
    }
}

fn send(worker: &mut Worker, parts: &[&[u8]]) -> Frame {
    worker
        .execute(
            Frame::Array(
                parts
                    .iter()
                    .map(|part| Frame::BulkString(part.to_vec()))
                    .collect(),
            ),
            #[cfg(feature = "lock-metrics")]
            &mut metrics::WorkerTimings::new(0),
        )
        .unwrap()
}

#[test]
fn periodic_sync_failure_during_traffic_fails_both_engines_closed() {
    for engine in [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }] {
        let fixture = JournalFixture::new(FsyncPolicy::Everysec);
        let handle = ShutdownHandle::new(4);
        let (mut aof, store) = Aof::open(fixture.0.clone()).unwrap();
        aof.fail_sync_for_test();
        let mut state = ServerState::new(handle.clone());
        state.runtime.persistence = aof.stats();
        state.aof = Some(aof);
        state.store = store;

        let db = Database::with_state(engine, state).unwrap();
        let mut writer = db.worker().unwrap();
        let mut reader = db.worker().unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut acknowledged = 0i64;
        loop {
            assert!(Instant::now() < deadline, "periodic sync was starved");
            let reply = send(&mut writer, &[b"INCR", b"counter"]);
            if reply == aof_error() {
                break;
            }
            acknowledged += 1;
            assert_eq!(reply, Frame::Integer(acknowledged));
        }
        assert!(acknowledged > 0);
        assert!(handle.draining());
        assert_eq!(send(&mut reader, &[b"GET", b"counter"]), aof_error());
        assert_eq!(send(&mut writer, &[b"INCR", b"counter"]), aof_error());
        drop(reader);
        drop(writer);
        assert!(
            db.finish()
                .unwrap_err()
                .to_string()
                .contains("synchronize AOF")
        );

        let (reopened, mut store) = Aof::open(fixture.0.clone()).unwrap();
        assert_eq!(reopened.stats().replayed_records, acknowledged as u64);
        assert_eq!(
            store.get(b"counter"),
            Some(&crate::storage::Value::String(
                acknowledged.to_string().into_bytes()
            ))
        );
    }
}

#[test]
fn exceeding_aof_effect_budget_rejects_the_request_before_any_mutation() {
    let fixture = JournalFixture::new(FsyncPolicy::No);
    let (aof, store) = Aof::open(fixture.0.clone()).unwrap();
    let mut state = ServerState::new(ShutdownHandle::new(4));
    state.runtime.persistence = aof.stats();
    state.aof = Some(aof);
    state.store = store;

    // An in-process frame can exceed the 32 MiB network limit. Three
    // 11 MiB keys could each produce both a delete and a replacement.
    let mut request = vec![Frame::BulkString(b"mSeT".to_vec())];
    for byte in b"abc" {
        request.push(Frame::BulkString(vec![*byte; 11 * 1024 * 1024]));
        request.push(Frame::BulkString(b"value".to_vec()));
    }
    assert_eq!(
        state.execute(Frame::Array(request)),
        Frame::Error("ERR command exceeds append-only record limits".into())
    );
    assert!(state.store.is_empty());
    assert_eq!(state.runtime.persistence.records_written, 0);
    assert!(!state.runtime.persistence.failed);
    assert_eq!(
        state.execute(Frame::Array(vec![
            Frame::BulkString(b"SET".to_vec()),
            Frame::BulkString(b"small".to_vec()),
            Frame::BulkString(b"ok".to_vec()),
        ])),
        Frame::SimpleString("OK".into())
    );
    state.finish().unwrap();
}

#[test]
fn pressure_cleanup_has_its_own_frame_and_a_failed_sync_blocks_later_execution() {
    for engine in [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }] {
        for fail_sync in [false, true] {
            let fixture = JournalFixture::new(FsyncPolicy::Always);
            let handle = ShutdownHandle::new(4);
            let (aof, mut store) = Aof::open(fixture.0.clone()).unwrap();
            let clock = store.manual_clock(100, 0);
            store.set_memory_limit(6);
            let mut state = ServerState::new(handle.clone());
            state.runtime.persistence = aof.stats();
            state.aof = Some(aof);
            state.store = store;
            let setup = [b"SET".as_slice(), b"due", b"123", b"PXAT", b"150"];
            assert_eq!(
                state.execute(Frame::Array(
                    setup.map(|arg| Frame::BulkString(arg.to_vec())).into()
                )),
                Frame::SimpleString("OK".into())
            );
            clock.store(150, Relaxed);
            if fail_sync {
                state.aof.as_mut().unwrap().fail_sync_for_test();
            }

            let db = Database::with_state(engine, state).unwrap();
            let mut client = db.worker().unwrap();
            let answer = send(&mut client, &[b"SET", b"live", b"ok"]);
            if fail_sync {
                assert_eq!(answer, aof_error());
                assert!(handle.draining());
                assert_eq!(send(&mut client, &[b"GET", b"live"]), aof_error());
            } else {
                assert_eq!(answer, Frame::SimpleString("OK".into()));
                handle.shutdown();
            }
            drop(client);
            assert_eq!(db.finish().is_err(), fail_sync);
            let (reopened, mut store) = Aof::open(fixture.0.clone()).unwrap();
            assert_eq!(
                reopened.stats().replayed_records,
                if fail_sync { 2 } else { 3 }
            );
            assert_eq!(reopened.stats().recovery_expirations, 0);
            assert_eq!(store.get(b"due"), None);
            assert_eq!(store.contains_key(b"live"), !fail_sync);
        }
    }
}

fn frame(parts: &[&[u8]]) -> Frame {
    Frame::Array(
        parts
            .iter()
            .map(|part| Frame::BulkString(part.to_vec()))
            .collect(),
    )
}

#[test]
fn evictions_beyond_one_frame_are_journaled_before_the_write() {
    const KEYS: u32 = 140_000;
    let fixture = JournalFixture::new(FsyncPolicy::No);
    let (aof, mut store) = Aof::open(fixture.0.clone()).unwrap();
    store.set_memory_policy(4 * KEYS as usize, EvictionPolicy::AllKeysLru);
    let mut state = ServerState::new(ShutdownHandle::new(4));
    state.runtime.persistence = aof.stats();
    state.aof = Some(aof);
    state.store = store;
    let keys: Vec<_> = (0..KEYS).map(u32::to_le_bytes).collect();
    for batch in keys.chunks(50_000) {
        let mut args = vec![b"MSET".as_slice()];
        args.extend(batch.iter().flat_map(|key| [key.as_slice(), b""]));
        assert_eq!(
            state.execute(frame(&args)),
            Frame::SimpleString("OK".into())
        );
    }
    assert_eq!(state.runtime.persistence.records_written, 3);
    let value = vec![0xff; 4 * KEYS as usize - 3];
    assert_eq!(
        state.execute(frame(&[b"SET", b"big", &value])),
        Frame::SimpleString("OK".into())
    );
    // More deletions than one frame can hold: one earlier frame, then one
    // frame with the remaining deletions and the write.
    assert_eq!(state.runtime.persistence.records_written, 5);
    assert_eq!(state.store.stats().evicted_keys, u64::from(KEYS));
    state.finish().unwrap();
    drop(state);
    let (reopened, mut store) = Aof::open(fixture.0.clone()).unwrap();
    assert_eq!(reopened.stats().replayed_records, 5);
    assert_eq!(store.len(), 1);
    assert_eq!(store.strlen(b"big"), value.len());
}

#[test]
fn eviction_shares_the_write_frame_and_a_failed_sync_blocks_later_execution() {
    for engine in [Engine::Mutex, Engine::Dedicated { queue_capacity: 1 }] {
        for fail_sync in [false, true] {
            let fixture = JournalFixture::new(FsyncPolicy::Always);
            let handle = ShutdownHandle::new(4);
            let (aof, mut store) = Aof::open(fixture.0.clone()).unwrap();
            store.set_memory_policy(4, EvictionPolicy::AllKeysLru);
            let mut state = ServerState::new(handle.clone());
            state.runtime.persistence = aof.stats();
            state.aof = Some(aof);
            state.store = store;
            assert_eq!(
                state.execute(frame(&[b"MSET", b"a", b"1", b"b", b"2"])),
                Frame::SimpleString("OK".into())
            );
            if fail_sync {
                state.aof.as_mut().unwrap().fail_sync_for_test();
            }
            let db = Database::with_state(engine, state).unwrap();
            let mut client = db.worker().unwrap();
            let answer = send(&mut client, &[b"SET", b"c", b"3"]);
            if fail_sync {
                assert_eq!(answer, aof_error());
                assert!(handle.draining());
                assert_eq!(send(&mut client, &[b"GET", b"a"]), aof_error());
            } else {
                assert_eq!(answer, Frame::SimpleString("OK".into()));
                handle.shutdown();
            }
            drop(client);
            assert_eq!(db.finish().is_err(), fail_sync);
            // The frame was written before the injected sync failure. Either
            // way recovery sees the eviction and the write together.
            let (reopened, mut store) = Aof::open(fixture.0.clone()).unwrap();
            assert_eq!(reopened.stats().replayed_records, 2);
            assert!(!store.contains_key(b"a"));
            assert!(store.contains_key(b"b") && store.contains_key(b"c"));
        }
    }
}
