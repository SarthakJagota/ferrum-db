use super::*;
use crate::persistence::Aof;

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
