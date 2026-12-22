use super::*;
use crate::command::{MAX_STRING_SIZE, execute};
use crate::protocol::Frame;
use crate::storage::Value;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

fn put(store: &mut Store, key: &[u8], value: &[u8], deadline: u64) {
    store.set(key.to_vec(), Value::String(value.to_vec()));
    store.set_expiry(key, Expiry::At(deadline)).unwrap();
}

fn send(store: &mut Store, args: &[&[u8]]) -> Frame {
    execute(
        Frame::Array(args.iter().map(|b| Frame::BulkString(b.to_vec())).collect()),
        store,
    )
}

fn bytes(store: &mut Store, key: &[u8]) -> Option<Vec<u8>> {
    store.get(key).map(|Value::String(v)| v.clone())
}

#[test]
fn expiration_demo() {
    let mut store = Store::new();
    let clock = store.manual_clock(1000, 0);
    store.set(b"keep".to_vec(), Value::String(b"yes".to_vec()));
    println!("keep: {:?}", store.lifetime(b"keep").unwrap());
    put(&mut store, b"key", b"old", 1010);
    println!("key: {:?}", store.lifetime(b"key").unwrap());
    clock.store(1009, Relaxed);
    let before = store.stats();
    let read = |s: &mut Store| bytes(s, b"key").map(|v| String::from_utf8(v).unwrap());
    let old = read(&mut store);
    println!("1009 ms: {old:?}, dataset={} bytes", before.dataset_bytes());
    assert_eq!(old.as_deref(), Some("old"));
    clock.store(1010, Relaxed);
    let missing = read(&mut store);
    let after = store.stats();
    println!(
        "1010 ms: {missing:?}, dataset={} bytes, lazy={}",
        after.dataset_bytes(),
        after.lazy_expirations
    );
    assert_eq!(missing, None);
    assert_eq!(before.dataset_bytes() - after.dataset_bytes(), 6);
    store.set(b"key".to_vec(), Value::String(b"new".to_vec()));
    clock.store(5000, Relaxed);
    let new = read(&mut store);
    println!(
        "5000 ms: {new:?}, {:?}, lazy={}",
        store.lifetime(b"key").unwrap(),
        store.stats().lazy_expirations
    );
    assert_eq!(new.as_deref(), Some("new"));
    assert_eq!(bytes(&mut store, b"keep").unwrap(), b"yes");
    assert_eq!(store.stats().lazy_expirations, 1);
}

#[test]
fn deadlines_can_be_replaced_removed_and_moved_in_either_direction() {
    let mut s = Store::new();
    let clock = s.manual_clock(100, 0);
    assert_eq!(s.set_expiry(b"k", Expiry::After(10)), Ok(Lifetime::Missing));
    s.set(b"k".to_vec(), Value::String(vec![]));
    assert_eq!(s.lifetime(b"k"), Ok(Lifetime::Persistent));
    for remaining_ms in [10, 20, 15, 15, 30] {
        let deadline_ms = 100 + remaining_ms;
        assert_eq!(
            s.set_expiry(b"k", Expiry::After(remaining_ms)),
            Ok(Lifetime::Volatile {
                deadline_ms,
                remaining_ms
            })
        );
        assert_eq!(s.stats().volatile_keys, 1);
    }
    for (now, remaining_ms) in [(129, 1), (80, 50)] {
        clock.store(now, Relaxed);
        assert_eq!(
            s.lifetime(b"k"),
            Ok(Lifetime::Volatile {
                deadline_ms: 130,
                remaining_ms
            })
        );
    }
    assert_eq!(s.set_expiry(b"k", Expiry::Remove), Ok(Lifetime::Persistent));
    clock.store(200, Relaxed);
    assert!(s.contains_key(b"k"));
    assert_eq!(s.stats().volatile_keys, 0);
    for expiry in [
        Expiry::After(0),
        Expiry::At(0),
        Expiry::At(199),
        Expiry::At(200),
    ] {
        put(&mut s, b"k", b"v", 300);
        assert_eq!(s.set_expiry(b"k", expiry), Ok(Lifetime::Missing));
        assert!(!s.contains_key(b"k"));
    }
    let stats = s.stats();
    assert_eq!(
        (
            stats.expired_keys,
            stats.lazy_expirations,
            stats.successful_deletions
        ),
        (4, 0, 0)
    );
    put(&mut s, b"k", b"v", 300);
    clock.store(301, Relaxed);
    assert_eq!(s.set_expiry(b"k", Expiry::After(50)), Ok(Lifetime::Missing));
    clock.store(201, Relaxed);
    assert_eq!(s.lifetime(b"k"), Ok(Lifetime::Missing));
}

#[test]
fn invalid_clock_and_relative_overflow_never_purge_live_entries() {
    assert_eq!(
        unix_ms(UNIX_EPOCH - Duration::from_secs(1)),
        Err(TimeError::BeforeEpoch)
    );
    assert_eq!(unix_ms(UNIX_EPOCH + Duration::from_micros(1999)), Ok(1));
    let mut s = Store::new();
    let clock = s.manual_clock(u64::MAX - 1, 0);
    put(&mut s, b"k", b"v", u64::MAX);
    assert_eq!(
        s.set_expiry(b"k", Expiry::After(2)),
        Err(TimeError::Overflow)
    );
    assert_eq!(
        s.lifetime(b"k"),
        Ok(Lifetime::Volatile {
            deadline_ms: u64::MAX,
            remaining_ms: 1
        })
    );
    clock.store(u64::MAX, Relaxed);
    assert_eq!(s.lifetime(b"k"), Ok(Lifetime::Missing));
    s.manual_clock(1, 0);
    put(&mut s, b"k", b"v", 10);
    s.manual_clock(u64::MAX, 1);
    assert_eq!(s.lifetime(b"k"), Err(TimeError::Overflow));
    assert!(s.contains_key(b"k"));
    assert_eq!(s.stats().volatile_keys, 1);
}

#[test]
fn lazy_removal_releases_actual_capacities_once_and_keeps_peak() {
    for (key, payload) in [
        (b"".as_slice(), b"".as_slice()),
        (b"\xff\0", b"\x80\xff"),
        (b"k", "水🦀".as_bytes()),
    ] {
        let mut s = Store::new();
        let clock = s.manual_clock(0, 0);
        let mut k = Vec::with_capacity(40);
        let mut v = Vec::with_capacity(80);
        k.extend_from_slice(key);
        v.extend_from_slice(payload);
        let capacity = k.capacity() + v.capacity();
        s.set(k, Value::String(v));
        s.set_expiry(key, Expiry::At(10)).unwrap();
        clock.store(9, Relaxed);
        assert_eq!(s.strlen(key), payload.len());
        assert_eq!(bytes(&mut s, key).unwrap(), payload);
        assert_eq!(s.stats().buffer_capacity_bytes(), capacity);
        clock.store(10, Relaxed);
        for _ in 0..3 {
            assert_eq!(s.get(key), None);
            assert_eq!(s.delete(key), None);
            let stats = s.stats();
            assert_eq!(
                (
                    stats.key_count,
                    stats.volatile_keys,
                    stats.dataset_bytes(),
                    stats.buffer_capacity_bytes()
                ),
                (0, 0, 0, 0)
            );
            assert_eq!(stats.peak_dataset_bytes, key.len() + payload.len());
            assert_eq!(
                (
                    stats.expired_keys,
                    stats.lazy_expirations,
                    stats.successful_writes,
                    stats.successful_deletions
                ),
                (1, 1, 1, 0)
            );
        }
    }
}

#[test]
fn set_and_batch_replacement_clear_deadlines_only_on_success() {
    let mut s = Store::new();
    let clock = s.manual_clock(1, 0);
    let ok = Frame::SimpleString("OK".into());
    for option in [b"NX", b"XX"] {
        put(&mut s, b"k", b"old", 10);
        let nx = option == b"NX";
        let reply = send(&mut s, &[b"SET", b"k", b"live", option]);
        if nx {
            assert_eq!(reply, Frame::NullBulkString);
            assert_eq!(bytes(&mut s, b"k").unwrap(), b"old");
            assert_eq!(s.stats().volatile_keys, 1);
        } else {
            assert_eq!(reply, ok);
            assert_eq!(s.lifetime(b"k"), Ok(Lifetime::Persistent));
        }
        put(&mut s, b"k", b"old", 10);
        clock.store(10, Relaxed);
        let reply = send(&mut s, &[b"SET", b"k", b"new", option]);
        assert_eq!(
            reply,
            if nx {
                Frame::SimpleString("OK".into())
            } else {
                Frame::NullBulkString
            }
        );
        assert_eq!(bytes(&mut s, b"k"), nx.then(|| b"new".to_vec()));
        assert_eq!(s.stats().volatile_keys, 0);
        clock.store(1, Relaxed);
    }
    put(&mut s, b"k", b"old", 10);
    assert_eq!(send(&mut s, &[b"SET", b"k", b"v"]), ok);
    assert_eq!(s.lifetime(b"k"), Ok(Lifetime::Persistent));
    put(&mut s, b"k", b"old", 10);
    put(&mut s, b"x", b"old", 20);
    let before = s.stats();
    assert!(matches!(
        send(&mut s, &[b"MSET", b"k", b"a", b"x"]),
        Frame::Error(_)
    ));
    assert_eq!(s.stats(), before);
    assert_eq!(bytes(&mut s, b"k").unwrap(), b"old");
    clock.store(10, Relaxed);
    assert_eq!(
        send(&mut s, &[b"MSET", b"k", b"a", b"x", b"b", b"k", b"c"]),
        ok
    );
    assert_eq!(bytes(&mut s, b"k").unwrap(), b"c");
    assert_eq!(s.stats().volatile_keys, 0);
    assert_eq!(s.stats().lazy_expirations, 3);
}

#[test]
fn in_place_commands_preserve_live_deadlines_and_restart_after_expiry() {
    let cases: &[(&[&[u8]], i64, i64)] = &[
        (&[b"INCR", b"k"], 5, 1),
        (&[b"DECR", b"k"], 3, -1),
        (&[b"INCRBY", b"k", b"9"], 13, 9),
        (&[b"DECRBY", b"k", b"9"], -5, -9),
        (&[b"APPEND", b"k", b"ab"], 3, 2),
        (&[b"STRLEN", b"k"], 1, 0),
    ];
    for &(args, live, expired) in cases {
        let mut s = Store::new();
        let clock = s.manual_clock(9, 0);
        put(&mut s, b"k", b"4", 10);
        assert_eq!(send(&mut s, args), Frame::Integer(live));
        assert_eq!(
            s.lifetime(b"k"),
            Ok(Lifetime::Volatile {
                deadline_ms: 10,
                remaining_ms: 1
            })
        );
        clock.store(10, Relaxed);
        assert_eq!(send(&mut s, args), Frame::Integer(expired));
        assert_eq!(s.stats().lazy_expirations, 1);
        assert_eq!(s.stats().volatile_keys, 0);
    }
}

#[test]
fn failed_mutations_preserve_value_and_deadline() {
    let mut s = Store::new();
    s.manual_clock(5, 0);
    let suffix = vec![0; MAX_STRING_SIZE];
    for (original, args) in [
        (b"bad".as_slice(), &[b"INCR".as_slice(), b"k"][..]),
        (b"9223372036854775807", &[b"INCR", b"k"]),
        (b"a", &[b"APPEND", b"k", &suffix]),
    ] {
        put(&mut s, b"k", original, 6);
        assert!(matches!(send(&mut s, args), Frame::Error(_)));
        assert_eq!(bytes(&mut s, b"k").unwrap(), original);
        assert_eq!(
            s.lifetime(b"k"),
            Ok(Lifetime::Volatile {
                deadline_ms: 6,
                remaining_ms: 1
            })
        );
    }
}

#[test]
fn physical_snapshots_and_duplicate_keys_distinguish_expiry_from_del() {
    let mut s = Store::new();
    let clock = s.manual_clock(0, 0);
    put(&mut s, b"x", b"1", 5);
    put(&mut s, b"y", b"2", 5);
    put(&mut s, b"z", b"3", 10);
    s.set(b"p".to_vec(), Value::String(vec![]));
    clock.store(5, Relaxed);
    assert_eq!(send(&mut s, &[b"DBSIZE"]), Frame::Integer(4));
    assert_eq!(
        send(&mut s, &[b"INFO", b"KEYSPACE"]),
        Frame::BulkString(b"# Keyspace\r\ndb0:keys=4,expires=3\r\n".to_vec())
    );
    assert_eq!(
        send(&mut s, &[b"MGET", b"x", b"p", b"z", b"x", b"z"]),
        Frame::Array(vec![
            Frame::NullBulkString,
            Frame::BulkString(vec![]),
            Frame::BulkString(vec![b'3']),
            Frame::NullBulkString,
            Frame::BulkString(vec![b'3'])
        ])
    );
    assert_eq!(
        send(&mut s, &[b"EXISTS", b"x", b"z", b"z"]),
        Frame::Integer(2)
    );
    assert_eq!(
        send(&mut s, &[b"DEL", b"y", b"y", b"z", b"z"]),
        Frame::Integer(1)
    );
    assert_eq!(send(&mut s, &[b"DBSIZE"]), Frame::Integer(1));
    let a = s.stats();
    assert_eq!(
        (
            a.expired_keys,
            a.lazy_expirations,
            a.successful_deletions,
            a.persistent_keys()
        ),
        (2, 2, 1, 1)
    );
    put(&mut s, b"t", b"x", 10);
    s.clear();
    assert_eq!(s.stats().volatile_keys, 0);
}

#[test]
fn command_time_is_sampled_once_and_only_when_needed() {
    let commands: &[&[&[u8]]] = &[
        &[b"MGET", b"a", b"b", b"a"],
        &[b"DEL", b"a", b"b"],
        &[b"EXISTS", b"a", b"b"],
        &[b"MSET", b"a", b"a", b"b", b"b"],
        &[b"APPEND", b"a", b"2"],
        &[b"INCR", b"a"],
        &[b"SET", b"a", b"3", b"NX"],
    ];
    for args in commands {
        let mut s = Store::new();
        s.manual_clock(0, 0);
        for key in [b"a", b"b"] {
            put(&mut s, key, b"1", 100);
        }
        let clock = s.manual_clock(99, 1);
        for noop in [
            &[b"PING".as_slice()][..],
            &[b"ECHO", b"x"],
            &[b"INFO"],
            &[b"DBSIZE"],
        ] {
            send(&mut s, noop);
        }
        assert_eq!(clock.load(Relaxed), 99);
        let response = send(&mut s, args);
        assert!(!matches!(response, Frame::Error(_)));
        assert_eq!(clock.load(Relaxed), 100, "{args:?}");
        assert_eq!(s.stats().expired_keys, 0);
        if args[0] == b"MGET" {
            assert_eq!(
                response,
                Frame::Array((0..3).map(|_| Frame::BulkString(vec![b'1'])).collect())
            );
            assert_eq!(
                send(&mut s, args),
                Frame::Array((0..3).map(|_| Frame::NullBulkString).collect())
            );
            assert_eq!(s.stats().expired_keys, 2);
        }
    }
    let mut s = Store::new();
    let clock = s.manual_clock(0, 1);
    s.set(vec![], Value::String(vec![]));
    assert!(s.contains_key(b""));
    assert_eq!(clock.load(Relaxed), 0);
}

// A small local probe with no timing assertion. Use --release --nocapture.
#[test]
fn repeated_reads_leave_persistent_and_volatile_records_unchanged() {
    use std::hint::black_box;
    use std::time::Instant;

    let mut s = Store::new();
    s.set(b"key".to_vec(), Value::String(vec![42; 32]));
    for mode in ["persistent", "volatile"] {
        if mode == "volatile" {
            s.set_expiry(b"key", Expiry::At(u64::MAX)).unwrap();
        }
        let before = s.stats();
        let start = Instant::now();
        for _ in 0..50_000 {
            black_box(s.get(black_box(b"key")).unwrap());
        }
        let elapsed = start.elapsed();
        assert_eq!(s.stats(), before);
        println!("{mode}: 50000 GET hits in {elapsed:?}");
    }
}
