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
