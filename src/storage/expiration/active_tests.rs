//! Manual-clock tests exercise production maintenance without scheduler waits.
use super::*;
use crate::command::execute;
use crate::protocol::Frame;
use std::sync::atomic::Ordering::Relaxed;

#[test]
fn replay_filters_final_deadlines_once_and_fails_safely_without_a_clock() {
    let mut store = Store::new();
    let now = store.manual_clock(u64::MAX, 1);
    store
        .replay_effects(vec![
            Effect::Put(b"keep", b"v", NonZeroU64::new(5)),
            Effect::Deadline(b"keep", None),
            Effect::Put(b"due", b"v", NonZeroU64::new(9)),
            Effect::Put(b"future", b"v", NonZeroU64::new(11)),
        ])
        .unwrap();
    assert_eq!(store.stats().expiration_index_entries, 2);
    assert_eq!(store.recovery_time(), Err(TimeError::Overflow));
    assert_eq!(store.len(), 3);
    now.store(10, Relaxed);
    let recovery_time = store.recovery_time().unwrap().unwrap();
    assert_eq!(store.recovery_expiration_batch(recovery_time).0, 1);
    store.reset_recovery_events();
    assert_eq!(now.load(Relaxed), 11);
    let stats = store.stats();
    assert_eq!(stats.key_count, 2);
    assert_eq!(stats.volatile_keys, 1);
    assert_eq!(stats.expiration_index_key_capacity_bytes, 6);
    assert_eq!(stats.dataset_bytes(), 12);
    assert_eq!(stats.peak_dataset_bytes, 12);
    assert_eq!(
        (
            stats.expired_keys,
            stats.active_expirations,
            stats.successful_writes
        ),
        (0, 0, 0)
    );
    assert!(store.entries.contains_key(b"keep".as_slice()));
}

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

#[test]
fn metadata_stress_replaces_deadlines_100000_times_without_accumulating_entries() {
    let mut store = Store::new();
    let clock = store.manual_clock(1, 0);
    let key = b"\xffhot\0";
    store.set(b"control".to_vec(), Value::String(b"persistent".to_vec()));
    set(&mut store, key, b"2");

    for deadline in 3..=100_002 {
        store.set_expiry(key, Expiry::At(deadline)).unwrap();
        let stats = store.stats();
        assert_eq!(stats.expiration_index_entries, 1);
        assert_eq!(stats.expiration_index_key_capacity_bytes, key.len());
    }
    assert_eq!(store.deadlines.records().next().unwrap().0.get(), 100_002);
    clock.store(100_001, Relaxed);
    assert_eq!(store.expire_due(64), Ok(0));

    for _ in 0..10_000 {
        assert_eq!(send(&mut store, &[b"PERSIST", key]), Frame::Integer(1));
        assert_eq!(store.stats().expiration_index_entries, 0);
        assert_eq!(store.stats().expiration_index_key_capacity_bytes, 0);
        assert_eq!(
            send(&mut store, &[b"EXPIRE", key, b"100", b"NX"]),
            Frame::Integer(1)
        );
        assert_eq!(
            send(&mut store, &[b"SET", key, b"new-value", b"KEEPTTL"]),
            Frame::SimpleString("OK".into())
        );
        assert_eq!(store.deadlines.records().next().unwrap().0.get(), 200_001);
        assert_eq!(send(&mut store, &[b"DEL", key]), Frame::Integer(1));
        assert_eq!(store.stats().expiration_index_entries, 0);
        set(&mut store, key, b"300000");
        assert_eq!(store.stats().expiration_index_entries, 1);
        assert_eq!(store.stats().expiration_index_key_capacity_bytes, key.len());
    }
    clock.store(200_001, Relaxed);
    assert_eq!(store.expire_due(64), Ok(0));
    assert_eq!(store.stats().key_count, 2);
    clock.store(300_000, Relaxed);
    assert_eq!(store.expire_due(64), Ok(1));
    let stats = store.stats();
    assert_eq!(stats.key_count, 1);
    assert_eq!(stats.expiration_index_entries, 0);
    assert_eq!(stats.expiration_index_key_capacity_bytes, 0);
    assert_eq!(stats.successful_deletions, 10_000);
    assert_eq!(stats.active_expirations, 1);
    assert_eq!(stats.lazy_expirations, 0);
    assert!(store.contains_key(b"control"));
    println!(
        "100000 deadline replacements, 10000 persist/expire/overwrite/delete/recreate rounds; index returned to zero"
    );
}

#[test]
fn active_reliability_drains_aligned_and_distributed_deadlines_in_bounded_batches() {
    const KEYS: u32 = 4096;
    const COHORT: u32 = 64;
    const BUDGET: usize = 37;
    let mut store = Store::new();
    let clock = store.manual_clock(1, 0);
    for i in 0..32u8 {
        store.set(vec![i], Value::String(vec![b'p']));
    }

    // One burst, plus 64 cohorts with a different deadline per cohort.
    for i in 0..KEYS {
        let key = i.to_le_bytes();
        set(&mut store, &key, b"10");
        let key = (KEYS + i).to_le_bytes();
        store.set(key.to_vec(), Value::String(b"distributed".to_vec()));
        store
            .set_expiry(&key, Expiry::At(u64::from(20 + i / COHORT)))
            .unwrap();
    }
    let before = store.stats();
    assert_eq!(before.key_count, 32 + (2 * KEYS) as usize);
    assert_eq!(
        before.expiration_index_key_capacity_bytes,
        (8 * KEYS) as usize
    );
    clock.store(10, Relaxed);

    let drain = |store: &mut Store, expected: usize| {
        let physical = store.len();
        let mut removed = 0;
        loop {
            let batch = store.expire_due(BUDGET).unwrap();
            assert!(batch <= BUDGET);
            removed += batch;
            assert_eq!(store.len(), physical - removed);
            if batch < BUDGET {
                break;
            }
        }
        assert_eq!(removed, expected);
    };
    drain(&mut store, KEYS as usize);

    // Move a quarter of the distributed keys past their original cohorts.
    for i in (0..KEYS).step_by(4) {
        let key = (KEYS + i).to_le_bytes();
        set(&mut store, &key, b"200");
    }
    for cohort in 0..KEYS / COHORT {
        clock.store(u64::from(20 + cohort), Relaxed);
        drain(&mut store, (COHORT * 3 / 4) as usize);
    }
    assert_eq!(store.len(), 32 + (KEYS / 4) as usize);
    clock.store(199, Relaxed);
    drain(&mut store, 0);
    clock.store(200, Relaxed);
    drain(&mut store, (KEYS / 4) as usize);
    let after = store.stats();
    assert_eq!(after.key_count, 32);
    assert_eq!(after.expiration_index_entries, 0);
    assert_eq!(after.expiration_index_key_capacity_bytes, 0);
    assert_eq!(after.dataset_bytes(), 64);
    assert_eq!(after.peak_dataset_bytes, before.peak_dataset_bytes);
    assert_eq!(after.active_expirations, u64::from(2 * KEYS));
    assert_eq!(after.expired_keys, after.active_expirations);
    assert_eq!(after.lazy_expirations, 0);
    for i in 0..32u8 {
        assert_eq!(store.get(&[i]), Some(&Value::String(vec![b'p'])));
    }
    println!(
        "{} active removals across {} cycles; budget={BUDGET}, lazy=0, persistent=32",
        after.active_expirations, after.expiration_cycles
    );
}
