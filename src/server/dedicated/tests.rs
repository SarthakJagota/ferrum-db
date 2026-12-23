use super::*;
use crate::server::{self, Engine, ShutdownHandle, Worker};
use std::io::Write;
use std::net::{Shutdown, TcpStream};

const LIMIT: Duration = Duration::from_secs(5);

fn increment() -> Frame {
    Frame::Array(vec![
        Frame::BulkString(b"INCR".to_vec()),
        Frame::BulkString(b"counter".to_vec()),
    ])
}

fn submit(sender: &SyncSender<Message>, reply: SyncSender<Response>) {
    sender.send(Message::Execute(increment(), reply)).unwrap();
}

// Run blocking scenarios behind a deadline, including owner shutdown and joins.
fn bounded(test: impl FnOnce() + Send + 'static) {
    let (done, wait) = mpsc::channel();
    let handle = thread::spawn(move || {
        test();
        done.send(()).unwrap();
    });
    wait.recv_timeout(LIMIT)
        .expect("engine scenario timed out or panicked");
    handle.join().unwrap();
}

fn call(session: &mut Session) -> io::Result<Frame> {
    session.execute(
        increment(),
        #[cfg(feature = "lock-metrics")]
        &mut Default::default(),
    )
}

#[test]
fn abandoned_and_full_reply_slots_do_not_block_or_replay() {
    bounded(|| {
        let owner = Owner::start(1, ServerState::new(ShutdownHandle::new(128)), None).unwrap();
        let mut live = owner.session().unwrap();
        let (abandoned, gone) = mpsc::sync_channel(1);
        drop(gone);
        submit(&owner.sender, abandoned);
        let (full, pending) = mpsc::sync_channel(1);
        submit(&owner.sender, full.clone());
        // Deliberately break the one-outstanding contract to exercise try_send(Full).
        submit(&owner.sender, full);
        assert_eq!(call(&mut live).unwrap(), Frame::Integer(4));
        assert_eq!(
            pending.recv_timeout(LIMIT).unwrap().frame,
            Frame::Integer(2)
        );
        assert!(pending.try_recv().is_err());
        assert_eq!(call(&mut live).unwrap(), Frame::Integer(5));
        owner.shutdown().unwrap();
        assert!(live.protocol_error().is_err());
        assert!(call(&mut live).is_err());
    });
}

#[test]
fn capacity_one_applies_backpressure_then_drains_on_last_sender_drop() {
    bounded(|| {
        let (tx, rx) = mpsc::sync_channel(1);
        let (first, a) = mpsc::sync_channel(1);
        let (second, b) = mpsc::sync_channel(1);
        submit(&tx, first);
        let Err(mpsc::TrySendError::Full(pending)) =
            tx.try_send(Message::Execute(increment(), second))
        else {
            panic!("inbox did not saturate");
        };
        let blocked = thread::spawn(move || tx.send(pending).unwrap());
        // Starting the consumer releases the producer without polling.
        let consumer =
            thread::spawn(move || run(rx, ServerState::new(ShutdownHandle::new(1)), None));
        assert_eq!(a.recv_timeout(LIMIT).unwrap().frame, Frame::Integer(1));
        assert_eq!(b.recv_timeout(LIMIT).unwrap().frame, Frame::Integer(2));
        blocked.join().unwrap();
        consumer.join().unwrap().unwrap();
    });
}

#[test]
fn owner_panic_during_a_request_wakes_worker_and_is_reported_on_join() {
    bounded(|| {
        let (sender, inbox) = mpsc::sync_channel(1);
        let lifetime = Arc::new(());
        let alive = Arc::downgrade(&lifetime);
        let thread = thread::spawn(move || {
            let _lifetime = lifetime;
            assert!(matches!(
                inbox.recv_timeout(LIMIT),
                Ok(Message::Execute(..))
            ));
            panic!("simulated owner failure after dequeue");
        });
        let owner = Owner {
            sender,
            alive,
            thread,
        };
        let mut session = owner.session().unwrap();
        assert!(
            call(&mut session)
                .unwrap_err()
                .to_string()
                .contains("restart")
        );
        assert!(owner.session().is_err());
        assert!(
            owner
                .shutdown()
                .unwrap_err()
                .to_string()
                .contains("panicked")
        );
    });
}

#[test]
fn disconnected_peer_after_submission_leaves_exactly_one_increment() {
    bounded(|| {
        let listener = server::bind("127.0.0.1:0").unwrap();
        let mut client =
            TcpStream::connect_timeout(&listener.local_addr().unwrap(), LIMIT).unwrap();
        client.set_write_timeout(Some(LIMIT)).unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.set_write_timeout(Some(LIMIT)).unwrap();

        let owner = Owner::start(1, ServerState::new(ShutdownHandle::new(128)), None).unwrap();
        let mut session = owner.session().unwrap();
        // Interpose a gate between submission and execution to avoid a TCP race.
        let (gate, pending) = mpsc::sync_channel(1);
        session.sender = gate;
        let worker = thread::spawn(move || {
            server::handle_connection(
                &stream,
                Worker::Dedicated(session),
                &ShutdownHandle::new(1),
                &server::ServerConfig::default(),
            )
        });
        client
            .write_all(b"*2\r\n$4\r\nINCR\r\n$7\r\ncounter\r\n")
            .unwrap();
        let request = pending.recv_timeout(LIMIT).unwrap();
        client.shutdown(Shutdown::Both).unwrap();
        drop(client);
        owner.sender.send(request).unwrap();
        // The OS may acknowledge a write before observing the close.
        let _ = worker.join().unwrap();
        let mut other = owner.session().unwrap();
        assert_eq!(call(&mut other).unwrap(), Frame::Integer(2));
        owner.shutdown().unwrap();
    });
}

#[test]
fn repeated_finite_servers_join_and_start_with_fresh_state() {
    bounded(|| {
        for _ in 0..20 {
            let owner = Owner::start(1, ServerState::new(ShutdownHandle::new(128)), None).unwrap();
            let mut session = owner.session().unwrap();
            assert_eq!(call(&mut session).unwrap(), Frame::Integer(1));
            owner.shutdown().unwrap();
            assert_eq!(session.alive.strong_count(), 0);
            server::serve_with_engine(std::iter::empty(), Engine::Dedicated { queue_capacity: 1 })
                .unwrap();
        }
    });
}

#[test]
fn invalid_capacity_is_rejected_before_allocation() {
    for queue_capacity in [0, server::MAX_CAPACITY + 1, usize::MAX] {
        let error =
            server::serve_with_engine(std::iter::empty(), Engine::Dedicated { queue_capacity })
                .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

#[test]
fn shutdown_behind_a_full_inbox_drains_admitted_work_and_ignores_abandoned_reply() {
    bounded(|| {
        let handle = ShutdownHandle::new(2);
        let (sender, inbox) = mpsc::sync_channel(1);
        let lifetime = Arc::new(());
        let alive = Arc::downgrade(&lifetime);
        let (open, gate) = mpsc::channel();
        let control = handle.clone();
        let thread = thread::spawn(move || {
            let _lifetime = lifetime;
            let mut state = ServerState::new(control);
            let clock = state.store.manual_clock(0, 0);
            state.execute(Frame::Array(
                [b"SET".as_slice(), b"due", b"value", b"PX", b"1"]
                    .into_iter()
                    .map(|b| Frame::BulkString(b.to_vec()))
                    .collect(),
            ));
            clock.store(1, std::sync::atomic::Ordering::Relaxed);
            let schedule = Schedule::new(Duration::from_millis(1), 1);
            gate.recv_timeout(LIMIT).unwrap();
            run(inbox, state, schedule)
        });
        let owner = Owner {
            sender,
            alive,
            thread,
        };
        let (abandoned, gone) = mpsc::sync_channel(1);
        drop(gone);
        submit(&owner.sender, abandoned);
        // The second request has passed the worker gate and cannot yet enqueue.
        let (reply, response) = mpsc::sync_channel(1);
        let Err(mpsc::TrySendError::Full(msg)) =
            owner.sender.try_send(Message::Execute(increment(), reply))
        else {
            panic!("expected full capacity-one inbox")
        };
        let tx = owner.sender.clone();
        let worker = thread::spawn(move || {
            tx.send(msg).unwrap();
            assert_eq!(
                response.recv_timeout(LIMIT).unwrap().frame,
                Frame::Integer(2)
            );
        });
        assert!(handle.shutdown());
        open.send(()).unwrap();
        worker.join().unwrap();
        let (reply, received) = mpsc::sync_channel(1);
        owner
            .sender
            .send(Message::Execute(
                Frame::Array(vec![
                    Frame::BulkString(b"INFO".to_vec()),
                    Frame::BulkString(b"STATS".to_vec()),
                ]),
                reply,
            ))
            .unwrap();
        let Frame::BulkString(bytes) = received.recv_timeout(LIMIT).unwrap().frame else {
            panic!("expected INFO");
        };
        let stats = String::from_utf8(bytes).unwrap();
        assert!(stats.contains("\r\nferrumdb_active_expirations:0\r\n"));
        assert!(stats.contains("\r\nferrumdb_expiration_index_entries:1\r\n"));
        owner.shutdown().unwrap();
    });
}
