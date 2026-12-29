use super::*;
use std::sync::atomic::Ordering::Relaxed;

fn pttl(store: &mut Store, key: &[u8], milliseconds: i64) {
    assert_eq!(send(store, &[b"PTTL", key]), Frame::Integer(milliseconds));
}

#[test]
fn all_four_units_set_the_same_deadline_and_expire_at_equality() {
    for (option, amount) in [
        (b"eX".as_slice(), b"3".as_slice()),
        (b"pX", b"3000"),
        (b"eXaT", b"5"),
        (b"pXaT", b"5000"),
    ] {
        let mut store = Store::new();
        let clock = store.manual_clock(2000, 0);
        let key = b"\xff\0\r\n";
        let value = b"\0\xff\r\n";
        assert_eq!(
            send(&mut store, &[b"sEt", key, value, option, amount]),
            ok()
        );
        assert_eq!(send(&mut store, &[b"GET", key]), bulk(value));
        assert_eq!(send(&mut store, &[b"TTL", key]), Frame::Integer(3));
        pttl(&mut store, key, 3000);
        clock.store(4999, Relaxed);
        pttl(&mut store, key, 1);
        assert_eq!(send(&mut store, &[b"GET", key]), bulk(value));
        clock.store(5000, Relaxed);
        pttl(&mut store, key, -2);
        assert_eq!(send(&mut store, &[b"GET", key]), Frame::NullBulkString);
        assert_eq!(store.stats().lazy_expirations, 1);
        assert_eq!(store.stats().buffer_capacity_bytes(), 0);
    }
}

#[test]
fn expiry_and_condition_can_appear_in_either_order() {
    for trailing_condition in [false, true] {
        let mut store = Store::new();
        let clock = store.manual_clock(1000, 0);
        for (condition, option, duration, value, ttl) in [
            (
                b"nX".as_slice(),
                b"eX".as_slice(),
                b"2".as_slice(),
                b"".as_slice(),
                2000,
            ),
            (b"xX", b"pX", b"3000", b"updated", 3000),
        ] {
            let suffix = if trailing_condition {
                [option, duration, condition]
            } else {
                [condition, option, duration]
            };
            let mut args = vec![b"SET".as_slice(), b"k", value];
            args.extend(suffix);
            assert_eq!(send(&mut store, &args), ok());
            pttl(&mut store, b"k", ttl);
            assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(value));
        }
        assert_eq!(
            send(
                &mut store,
                &[b"SET", b"k", b"rejected", b"NX", b"PXAT", b"1"]
            ),
            Frame::NullBulkString
        );
        pttl(&mut store, b"k", 3000);
        clock.store(3000, Relaxed);
        assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"updated"));
        clock.store(4000, Relaxed);
        assert_eq!(
            send(
                &mut store,
                &[b"SET", b"k", b"rejected", b"PX", b"10", b"XX"]
            ),
            Frame::NullBulkString
        );
        assert_eq!(
            send(&mut store, &[b"SET", b"k", b"new", b"NX", b"PX", b"50"]),
            ok()
        );
        pttl(&mut store, b"k", 50);
        assert_eq!(store.stats().expired_keys, 1);
        assert_eq!(store.stats().rejected_conditional_writes, 2);
    }
}

#[test]
fn keepttl_preserves_the_absolute_deadline_and_plain_set_clears_it() {
    let mut store = Store::new();
    let clock = store.manual_clock(0, 0);
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"new", b"KEEPTTL", b"NX"]),
        ok()
    );
    pttl(&mut store, b"k", -1);
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"first", b"PX", b"10"]),
        ok()
    );
    clock.store(5, Relaxed);
    let before = store.stats();
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"no", b"NX", b"KEEPTTL"]),
        Frame::NullBulkString
    );
    assert_eq!(
        store.stats().rejected_conditional_writes,
        before.rejected_conditional_writes + 1
    );
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"first"));
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"second", b"XX", b"kEePtTl"]),
        ok()
    );
    pttl(&mut store, b"k", 5);

    clock.store(10, Relaxed);
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"no", b"KEEPTTL", b"XX"]),
        Frame::NullBulkString
    );
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"third", b"KEEPTTL", b"NX"]),
        ok()
    );
    pttl(&mut store, b"k", -1);
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"fourth", b"PX", b"5"]),
        ok()
    );
    assert_eq!(send(&mut store, &[b"SET", b"k", b"permanent"]), ok());
    clock.store(15, Relaxed);
    pttl(&mut store, b"k", -1);
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"permanent"));
    assert_eq!(store.stats().lazy_expirations, 1);
}

#[test]
fn past_absolute_deadlines_apply_only_after_the_condition() {
    for (option, amount) in [
        (b"EXAT".as_slice(), b"1".as_slice()),
        (b"PXAT", b"1999"),
        (b"PXAT", b"2000"),
    ] {
        let mut store = Store::new();
        store.manual_clock(2000, 0);
        assert_eq!(
            send(&mut store, &[b"SET", b"k", b"live", b"PX", b"3000"]),
            ok()
        );
        let before = store.stats();

        assert_eq!(
            send(
                &mut store,
                &[b"SET", b"k", b"rejected", option, amount, b"NX"]
            ),
            Frame::NullBulkString
        );
        pttl(&mut store, b"k", 3000);
        assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"live"));
        assert_eq!(
            send(
                &mut store,
                &[
                    b"SET",
                    b"k",
                    b"discarded replacement",
                    b"XX",
                    option,
                    amount
                ]
            ),
            ok()
        );
        let stats = store.stats();
        assert_eq!(stats.key_count, 0);
        assert_eq!(stats.volatile_keys, 0);
        assert_eq!(stats.buffer_capacity_bytes(), 0);
        assert_eq!(stats.peak_dataset_bytes, before.peak_dataset_bytes);
        assert_eq!(stats.successful_writes, before.successful_writes + 1);
        assert_eq!(
            (
                stats.expired_keys,
                stats.lazy_expirations,
                stats.successful_deletions
            ),
            (1, 0, 0)
        );
        pttl(&mut store, b"k", -2);
        assert_eq!(
            send(&mut store, &[b"SET", b"k", b"no", option, amount, b"XX"]),
            Frame::NullBulkString
        );
        assert_eq!(
            send(&mut store, &[b"SET", b"k", b"now", option, amount, b"NX"]),
            ok()
        );
        assert_eq!(store.stats().expired_keys, 2);
        assert_eq!(store.stats().map_capacity, stats.map_capacity);
        assert!(store.is_empty());
    }
}

#[test]
fn malformed_suffixes_and_bad_numbers_leave_live_data_untouched() {
    let mut store = Store::new();
    let clock = store.manual_clock(1000, 1);
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"live", b"PX", b"500"]),
        ok()
    );
    let before = store.stats();
    for suffix in [
        &[b"EX".as_slice()][..],
        &[b"PX"],
        &[b"EXAT"],
        &[b"PXAT"],
        &[b"NX", b"XX"],
        &[b"NX", b"NX"],
        &[b"EX", b"1", b"EX", b"2"],
        &[b"PX", b"1", b"PX", b"2"],
        &[b"EXAT", b"1", b"EXAT", b"2"],
        &[b"PXAT", b"1", b"PXAT", b"2"],
        &[b"KEEPTTL", b"KEEPTTL"],
        &[b"EX", b"1", b"PX", b"1"],
        &[b"KEEPTTL", b"EXAT", b"1"],
        &[b"PXAT", b"1", b"KEEPTTL"],
        &[b"PX", b"1", b"GET"],
        &[b"PX\0", b"1"],
        // As in Redis, a later bad option wins over an earlier bad lifetime.
        &[b"EX", b"abc", b"GET"],
        &[b"PX", b"0", b"NX", b"XX"],
        &[b"EXAT", b"-1", b"KEEPTTL"],
    ] {
        let mut args = vec![b"SET".as_slice(), b"k", b"bad"];
        args.extend_from_slice(suffix);
        assert_error(send(&mut store, &args), "ERR syntax error");
    }
    for option in [b"EX".as_slice(), b"PX", b"EXAT", b"PXAT"] {
        for amount in [b"0".as_slice(), b"-1"] {
            assert_error(
                send(&mut store, &[b"SET", b"k", b"bad", option, amount]),
                "ERR invalid expire time in 'set' command",
            );
        }
        for amount in [
            b"".as_slice(),
            b"01",
            b"+1",
            b"1.0",
            b"9223372036854775808",
            b"\xff",
        ] {
            assert_error(
                send(&mut store, &[b"SET", b"k", b"bad", option, amount]),
                "ERR value is not an integer or out of range",
            );
        }
    }
    assert_eq!(clock.load(Relaxed), 1001);
    assert_eq!(store.stats(), before);
    pttl(&mut store, b"k", 499);
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"live"));
}

#[test]
fn overflow_is_checked_before_cleanup_and_at_the_signed_limit() {
    let mut store = Store::new();
    let clock = store.manual_clock(10, 0);
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"live", b"PX", b"10"]),
        ok()
    );
    let before = store.stats();
    for option in [b"EX".as_slice(), b"EXAT"] {
        assert_error(
            send(
                &mut store,
                &[b"SET", b"k", b"bad", option, b"9223372036854776"],
            ),
            "ERR invalid expire time in 'set' command",
        );
    }
    clock.store(20, Relaxed);
    assert_error(
        send(
            &mut store,
            &[b"SET", b"k", b"bad", b"PX", b"9223372036854775807", b"XX"],
        ),
        "ERR invalid expire time in 'set' command",
    );
    assert_eq!(store.stats(), before);
    assert_eq!(
        send(
            &mut store,
            &[b"SET", b"k", b"new", b"PX", b"9223372036854775787", b"NX"]
        ),
        ok()
    );
    pttl(&mut store, b"k", i64::MAX - 20);
    assert_eq!(store.stats().expired_keys, 1);
    assert_eq!(
        send(
            &mut store,
            &[b"SET", b"k", b"new", b"PXAT", b"9223372036854775807"]
        ),
        ok()
    );
    pttl(&mut store, b"k", i64::MAX - 20);
}

#[test]
fn set_observes_time_once_and_reports_clock_failure_when_needed() {
    let mut store = Store::new();
    let clock = store.manual_clock(50, 1);
    assert_eq!(send(&mut store, &[b"SET", b"k", b"a", b"PX", b"3"]), ok());
    assert_eq!(clock.load(Relaxed), 51);
    assert_eq!(
        send(&mut store, &[b"SET", b"k", b"b", b"XX", b"KEEPTTL"]),
        ok()
    );
    assert_eq!(clock.load(Relaxed), 52);
    pttl(&mut store, b"k", 1);

    store.manual_clock(u64::MAX, 1);
    let before = store.stats();
    for suffix in [
        &[b"EX".as_slice(), b"1"][..],
        &[b"PX", b"1"],
        &[b"EXAT", b"1"],
        &[b"PXAT", b"1"],
        &[b"KEEPTTL"],
        &[b"NX"],
        &[b"XX"],
    ] {
        let mut args = vec![b"SET".as_slice(), b"k", b"bad"];
        args.extend_from_slice(suffix);
        assert_error(send(&mut store, &args), "ERR expiration clock unavailable");
        assert_eq!(store.stats(), before);
    }
    // Unrelated persistent and missing records can be handled without a clock.
    assert_eq!(
        send(&mut store, &[b"SET", b"fresh", b"v", b"NX", b"KEEPTTL"]),
        ok()
    );
    store.manual_clock(52, 0);
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"b"));
    pttl(&mut store, b"k", 1);
    pttl(&mut store, b"fresh", -1);
}

#[test]
fn timed_set_counts_retained_bytes_and_enforces_the_string_limit() {
    let mut store = Store::new();
    let clock = store.manual_clock(1, 0);
    let key = b"\x00\xff";
    let payload = vec![17; MAX_STRING_SIZE];
    let request = Frame::Array(vec![
        bulk(b"SET"),
        bulk(key),
        Frame::BulkString(payload),
        bulk(b"PX"),
        bulk(b"8"),
    ]);
    assert_eq!(execute(request, &mut store), ok());
    let before = store.stats();
    assert_eq!(before.value_bytes, MAX_STRING_SIZE);
    assert_eq!(before.volatile_keys, 1);
    let oversize = Frame::Array(vec![
        bulk(b"SET"),
        bulk(key),
        Frame::BulkString(vec![0; MAX_STRING_SIZE + 1]),
        bulk(b"KEEPTTL"),
        bulk(b"NX"),
    ]);
    assert_error(
        execute(oversize, &mut store),
        "ERR string exceeds configured limit",
    );
    assert_eq!(store.stats(), before);
    assert_eq!(send(&mut store, &[b"SET", key, b"", b"PXAT", b"20"]), ok());
    let stats = store.stats();
    assert_eq!(stats.dataset_bytes(), key.len());
    assert_eq!(stats.value_capacity_bytes, 0);
    assert_eq!(stats.key_capacity_bytes, before.key_capacity_bytes);
    assert_eq!(stats.peak_dataset_bytes, before.peak_dataset_bytes);
    assert_eq!(stats.successful_writes, 2);
    clock.store(9, Relaxed);
    assert_eq!(send(&mut store, &[b"GET", key]), bulk(b""));
    pttl(&mut store, key, 11);
    clock.store(20, Relaxed);
    pttl(&mut store, key, -2);
    assert_eq!(store.stats().buffer_capacity_bytes(), 0);
    assert_eq!(store.stats().expired_keys, 1);
}
