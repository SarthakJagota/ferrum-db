use super::*;
use crate::command::execute;
use crate::protocol::Frame;
use std::sync::atomic::Ordering::Relaxed;

fn send(store: &mut Store, args: &[&[u8]]) -> Frame {
    execute(
        Frame::Array(
            args.iter()
                .map(|arg| Frame::BulkString(arg.to_vec()))
                .collect(),
        ),
        store,
    )
}

fn ok(store: &mut Store, args: &[&[u8]]) {
    assert_eq!(send(store, args), Frame::SimpleString("OK".into()));
}

fn oom(reply: Frame) {
    assert!(matches!(reply, Frame::Error(message) if message.starts_with("OOM ")));
}

fn limited(bytes: usize) -> Store {
    let mut store = Store::new();
    store.set_memory_limit(bytes);
    store
}

#[test]
fn zero_is_unlimited_and_capacity_is_observed_separately() {
    let mut store = limited(0);
    let mut buffer = Vec::with_capacity(2048);
    buffer.extend_from_slice(b"value");
    store
        .try_set(b"key".to_vec(), Value::String(buffer))
        .unwrap();
    let stats = store.stats();
    assert_eq!(stats.maxmemory, 0);
    assert_eq!(stats.dataset_bytes(), 8);
    assert_eq!(stats.value_capacity_bytes, 2048);
    assert!(!stats.memory_over_budget());
    assert_eq!(stats.available_memory_bytes(), 0);
}

#[test]
fn binary_empty_at_limit_and_net_overwrites_preserve_accounting() {
    let mut store = limited(6);
    ok(&mut store, &[b"SET", b"\xff\0", b""]);
    ok(&mut store, &[b"SET", b"a", b"12"]);
    assert_eq!(store.stats().available_memory_bytes(), 1);
    ok(&mut store, &[b"SET", b"a", b"123"]);
    let before = store.stats();
    assert_eq!(before.dataset_bytes(), 6);
    oom(send(&mut store, &[b"SET", b"a", b"1234"]));
    assert_eq!(store.get(b"a"), Some(&Value::String(b"123".to_vec())));
    let after = store.stats();
    assert_eq!(
        after,
        crate::storage::StorageStats {
            memory_rejections: 1,
            ..before
        }
    );
    ok(&mut store, &[b"SET", b"a", b"1"]);
    assert_eq!(store.stats().dataset_bytes(), 4);
    assert_eq!(store.stats().peak_dataset_bytes, 6);
    assert_eq!(send(&mut store, &[b"DEL", b"\xff\0"]), Frame::Integer(1));
    ok(&mut store, &[b"SET", b"z", b"abc"]);
}

#[test]
fn conditional_and_expiring_sets_validate_before_charging() {
    let mut store = limited(4);
    store.manual_clock(100, 0);
    ok(&mut store, &[b"SET", b"key", b"n", b"PX", b"40"]);
    let before = store.stats();
    oom(send(
        &mut store,
        &[b"SET", b"key", b"big", b"XX", b"KEEPTTL"],
    ));
    oom(send(&mut store, &[b"SET", b"key", b"big", b"EX", b"1"]));
    assert_eq!(
        send(&mut store, &[b"SET", b"key", b"big", b"NX"]),
        Frame::NullBulkString
    );
    assert_eq!(
        send(&mut store, &[b"SET", b"off", b"big", b"XX"]),
        Frame::NullBulkString
    );
    assert_eq!(send(&mut store, &[b"PTTL", b"key"]), Frame::Integer(40));
    assert_eq!(store.stats().expiration_index_key_capacity_bytes, 3);
    assert_eq!(
        store.stats(),
        crate::storage::StorageStats {
            memory_rejections: 2,
            rejected_conditional_writes: 2,
            ..before
        }
    );
    ok(
        &mut store,
        &[b"SET", b"key", b"arbitrarily longer", b"PXAT", b"100"],
    );
    assert_eq!(store.stats().dataset_bytes(), 0);
    assert_eq!(store.stats().expiration_index_entries, 0);
}

#[test]
fn append_and_arithmetic_admit_only_the_final_decimal_or_string_length() {
    let mut store = limited(3);
    ok(&mut store, &[b"SET", b"n", b"9"]);
    assert_eq!(send(&mut store, &[b"INCR", b"n"]), Frame::Integer(10));
    assert_eq!(send(&mut store, &[b"DECR", b"n"]), Frame::Integer(9));
    oom(send(&mut store, &[b"INCRBY", b"n", b"991"]));
    assert_eq!(
        send(&mut store, &[b"APPEND", b"n", b"8"]),
        Frame::Integer(2)
    );
    oom(send(&mut store, &[b"APPEND", b"n", b"0"]));
    assert_eq!(
        send(&mut store, &[b"DECRBY", b"n", b"89"]),
        Frame::Integer(9)
    );
    assert_eq!(store.stats().memory_rejections, 2);
    assert_eq!(store.stats().dataset_bytes(), 2);
    assert!(
        matches!(send(&mut store, &[b"APPEND", b"n", &vec![0; crate::protocol::MAX_BULK_SIZE]]),
        Frame::Error(message) if message == "ERR string exceeds configured limit")
    );
    assert_eq!(store.stats().memory_rejections, 2);
}

#[test]
fn mset_accounts_for_last_duplicates_and_keeps_all_live_targets_on_oom() {
    let mut store = limited(8);
    store.manual_clock(100, 0);
    ok(&mut store, &[b"SET", b"a", b"123", b"PX", b"20"]);
    ok(&mut store, &[b"SET", b"b", b"456"]);
    let before = store.stats();
    oom(send(&mut store, &[b"MSET", b"a", b"", b"b", b"2345678"]));
    assert_eq!(
        store.stats(),
        crate::storage::StorageStats {
            memory_rejections: 1,
            ..before
        }
    );
    assert_eq!(send(&mut store, &[b"PTTL", b"a"]), Frame::Integer(20));
    assert_eq!(store.get(b"b"), Some(&Value::String(b"456".to_vec())));
    ok(
        &mut store,
        &[
            b"MSET",
            b"a",
            b"large intermediate value",
            b"b",
            b"",
            b"a",
            b"final",
        ],
    );
    assert_eq!(store.stats().dataset_bytes(), 7);
    assert_eq!(store.stats().peak_dataset_bytes, 8);
    assert_eq!(store.stats().expiration_index_entries, 0);
    assert_eq!(store.stats().successful_writes, 5);
}

#[test]
fn expired_keys_can_free_budget_but_cleanup_is_bounded_and_uses_one_timestamp() {
    let mut store = limited(100);
    let clock = store.manual_clock(100, 1);
    for marker in 0..18u8 {
        store
            .try_set(vec![marker], Value::String(vec![0; 4]))
            .unwrap();
        assert!(matches!(
            send(&mut store, &[b"PEXPIRE", &[marker], b"100"]),
            Frame::Integer(1)
        ));
    }
    clock.store(1000, Relaxed);
    oom(send(&mut store, &[b"SET", b"x", &[1; 100]]));
    assert_eq!(clock.load(Relaxed), 1001);
    assert_eq!(
        store.stats().memory_pressure_expirations,
        PRESSURE_BATCH as u64
    );
    assert_eq!(store.stats().active_expirations, 0);
    assert_eq!(store.stats().dataset_bytes(), 10);
    assert_eq!(store.stats().expiration_index_entries, 2);
    ok(&mut store, &[b"SET", b"x", &[1; 99]]);
    assert_eq!(store.stats().dataset_bytes(), 100);
    assert_eq!(store.stats().memory_rejections, 1);
    assert_eq!(store.stats().expired_keys, 18);
}

#[test]
fn recovered_over_budget_allows_neutral_and_shrinking_changes() {
    let mut store = Store::new();
    store.manual_clock(100, 0);
    ok(&mut store, &[b"SET", b"a", b"abc"]);
    store.set_memory_limit(2);
    assert!(store.stats().memory_over_budget());
    ok(&mut store, &[b"SET", b"a", b"xyz"]);
    assert_eq!(
        send(&mut store, &[b"EXPIRE", b"a", b"60"]),
        Frame::Integer(1)
    );
    assert_eq!(store.stats().expiration_index_entries, 1);
    assert_eq!(send(&mut store, &[b"PERSIST", b"a"]), Frame::Integer(1));
    oom(send(&mut store, &[b"SET", b"a", b"large"]));
    ok(&mut store, &[b"SET", b"a", b"xy"]);
    assert!(store.stats().memory_over_budget());
    ok(&mut store, &[b"SET", b"a", b"x"]);
    assert!(!store.stats().memory_over_budget());
}
