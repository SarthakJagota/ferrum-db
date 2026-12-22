//! Manual-clock tests exercise production maintenance without scheduler waits.
use super::*;
use crate::command::execute;
use crate::protocol::Frame;
use std::sync::atomic::Ordering::Relaxed;

fn send(store: &mut Store, parts: &[&[u8]]) -> Frame {
    execute(
        Frame::Array(
            parts
                .iter()
                .map(|v| Frame::BulkString(v.to_vec()))
                .collect(),
        ),
        store,
    )
}

fn set(store: &mut Store, key: &[u8], at: &[u8]) {
    assert_eq!(
        send(store, &[b"SET", key, b"v", b"PXAT", at]),
        Frame::SimpleString("OK".into())
    );
}

#[test]
fn active_batches_use_one_time_and_reclaim_only_the_earliest_due_keys() {
    let mut store = Store::new();
    let clock = store.manual_clock(9, 0);
    assert_eq!(store.expire_due(8), Ok(0));
    store.set(b"keep".to_vec(), Value::String(b"persistent".to_vec()));
    assert_eq!(store.expire_due(8), Ok(0));
    assert_eq!(store.stats().expiration_cycles, 0);
    for (key, deadline) in [
        (b"\xff".as_slice(), b"11"),
        (b"\0", b"11"),
        (b"", b"10"),
        (b"future", b"12"),
    ] {
        set(&mut store, key, deadline);
    }
    let peak = store.stats().peak_dataset_bytes;
    assert_eq!(store.expire_due(0), Ok(0));
    assert_eq!(store.expire_due(8), Ok(0));
    assert_eq!(store.stats().expiration_cycles, 1);

    clock.store(10, Relaxed);
    assert_eq!(store.expire_due(8), Ok(1));
    let clock = store.manual_clock(11, 1);
    assert_eq!(store.expire_due(1), Ok(1));
    assert_eq!(clock.load(Relaxed), 12);
    // Same timestamp for the whole second run. At 11 the last key is still future.
    clock.store(11, Relaxed);
    assert_eq!(store.expire_due(8), Ok(1));
    assert_eq!(clock.load(Relaxed), 12);
    assert_eq!(
        store
            .deadlines
            .records()
            .map(|(d, _)| d.get())
            .collect::<Vec<_>>(),
        [12]
    );
    assert_eq!(store.expire_due(8), Ok(1));
    assert_eq!(store.expire_due(8), Ok(0));
    let stats = store.stats();
    assert_eq!(stats.key_count, 1);
    assert_eq!(stats.dataset_bytes(), b"keeppersistent".len());
    assert_eq!(stats.buffer_capacity_bytes(), b"keeppersistent".len());
    assert_eq!(stats.expiration_index_key_capacity_bytes, 0);
    assert_eq!(stats.peak_dataset_bytes, peak);
    assert_eq!(stats.expired_keys, 4);
    assert_eq!(stats.expiration_cycles, 5);
    assert_eq!(stats.active_expirations, 4);
    assert_eq!(stats.lazy_expirations, 0);
    assert_eq!(stats.successful_deletions, 0);
}

#[test]
fn foreground_updates_keep_only_current_deadlines() {
    let mut store = Store::new();
    let clock = store.manual_clock(1, 0);
    for key in [
        b"replace".as_slice(),
        b"persist",
        b"plain",
        b"keep",
        b"delete",
        b"lazy",
        b"instant",
        b"mset",
    ] {
        set(&mut store, key, b"10");
    }
    set(&mut store, b"replace", b"30");
    send(&mut store, &[b"PERSIST", b"persist"]);
    send(&mut store, &[b"SET", b"plain", b"x", b"XX"]);
    send(&mut store, &[b"SET", b"keep", b"x", b"KEEPTTL"]);
    send(&mut store, &[b"DEL", b"delete"]);
    send(&mut store, &[b"MSET", b"mset", b"x", b"mset", b"y"]);
    send(&mut store, &[b"PEXPIRE", b"instant", b"0"]);
    assert_eq!(store.stats().expiration_index_entries, 3);
    assert_eq!(
        store.stats().expiration_index_key_capacity_bytes,
        b"replacekeeplazy".len()
    );

    clock.store(10, Relaxed);
    assert_eq!(send(&mut store, &[b"GET", b"lazy"]), Frame::NullBulkString);
    set(&mut store, b"lazy", b"40");
    assert_eq!(store.expire_due(64), Ok(1));
    assert_eq!(store.expire_due(64), Ok(0));
    let stats = store.stats();
    assert_eq!(
        (
            stats.expired_keys,
            stats.lazy_expirations,
            stats.active_expirations,
            stats.successful_deletions
        ),
        (3, 1, 1, 1)
    );
    assert_eq!(stats.expiration_index_entries, 2);
    for key in [
        b"replace".as_slice(),
        b"persist",
        b"plain",
        b"mset",
        b"lazy",
    ] {
        assert!(store.contains_key(key));
    }
    clock.store(30, Relaxed);
    assert_eq!(store.expire_due(64), Ok(1));
    assert!(store.contains_key(b"lazy"));
    set(&mut store, b"replace", b"100");
    clock.store(40, Relaxed);
    assert_eq!(store.expire_due(64), Ok(1));
    assert!(store.contains_key(b"replace"));
    store.clear();
    assert_eq!(store.stats().expiration_index_entries, 0);
    assert_eq!(store.stats().expiration_index_key_capacity_bytes, 0);
}

#[test]
fn repeated_deadline_changes_reuse_the_key_buffer_and_leave_one_record() {
    let mut store = Store::new();
    let clock = store.manual_clock(1, 0);
    set(&mut store, b"\xff\0", b"2");
    let (_, key) = store.deadlines.records().next().unwrap();
    let allocation = key.as_ptr();
    for deadline in 3..=5000u64 {
        store.set_expiry(b"\xff\0", Expiry::At(deadline)).unwrap();
        let mut records = store.deadlines.records();
        let (time, key) = records.next().unwrap();
        assert_eq!(time.get(), deadline);
        assert_eq!(key.as_ptr(), allocation);
        assert!(records.next().is_none());
        assert_eq!(store.stats().expiration_index_entries, 1);
    }
    clock.store(4999, Relaxed);
    assert_eq!(store.expire_due(1), Ok(0));
    clock.store(5000, Relaxed);
    assert_eq!(store.expire_due(1), Ok(1));
    assert_eq!(store.stats().active_expirations, 1);
}

#[test]
fn maintenance_retries_after_clock_failure_and_handles_wall_clock_changes() {
    let mut store = Store::new();
    store.manual_clock(90, 0);
    set(&mut store, b"a", b"110");
    set(&mut store, b"b", b"160");
    store.manual_clock(u64::MAX, 1);
    let before = store.stats();
    assert_eq!(store.expire_due(10), Err(TimeError::Overflow));
    let mut expected = before;
    expected.expiration_clock_errors += 1;
    assert_eq!(store.stats(), expected);
    let clock = store.manual_clock(130, 0);
    assert_eq!(store.expire_due(10), Ok(1));
    clock.store(80, Relaxed);
    assert_eq!(store.expire_due(10), Ok(0));
    assert!(!store.contains_key(b"a"));
    assert!(store.contains_key(b"b"));
    clock.store(190, Relaxed);
    assert_eq!(store.expire_due(10), Ok(1));
    assert_eq!(store.stats().active_expirations, 2);
    assert_eq!(store.stats().expiration_cycles, 3);
    assert_eq!(store.stats().expiration_clock_errors, 1);
}
