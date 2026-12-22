use super::*;
use crate::storage::parse_integer;
use std::sync::atomic::Ordering::Relaxed;

fn integer(store: &mut Store, args: &[&[u8]], expected: i64) {
    assert_eq!(send(store, args), Frame::Integer(expected), "{args:?}");
}

#[test]
fn signed_units_and_ttl_rounding_at_the_deadline() {
    let mut store = Store::new();
    let clock = store.manual_clock(100, 0);
    let key = b"\0\xff\r\n";
    integer(&mut store, &[b"TtL", key], -2);
    integer(&mut store, &[b"pTtL", key], -2);
    assert_eq!(
        send(&mut store, &[b"SET", key, b""]),
        Frame::SimpleString("OK".into())
    );
    integer(&mut store, &[b"TtL", key], -1);
    integer(&mut store, &[b"pTtL", key], -1);
    integer(&mut store, &[b"eXpIrE", key, b"2"], 1);
    for (now, seconds, milliseconds) in [
        (100, 2, 2000),
        (600, 2, 1500),
        (601, 1, 1499),
        (1600, 1, 500),
        (1601, 0, 499),
        (2099, 0, 1),
        (2100, -2, -2),
        (2101, -2, -2),
    ] {
        clock.store(now, Relaxed);
        integer(&mut store, &[b"TTL", key], seconds);
        integer(&mut store, &[b"PTTL", key], milliseconds);
    }
    let stats = store.stats();
    assert_eq!(
        (
            stats.expired_keys,
            stats.lazy_expirations,
            stats.volatile_keys
        ),
        (1, 1, 0)
    );
    assert_eq!(stats.buffer_capacity_bytes(), 0);
}

#[test]
fn conditional_expiry_combines_options_and_preserves_rejected_deadlines() {
    let cases: &[(&[&[u8]], [bool; 4])] = &[
        // Persistent, then a deadline shorter than, equal to or longer than the proposal.
        (&[], [true, true, true, true]),
        (&[b"nX"], [true, false, false, false]),
        (&[b"xX"], [false, true, true, true]),
        (&[b"gT"], [false, true, false, false]),
        (&[b"lT"], [true, false, false, true]),
        (&[b"XX", b"GT"], [false, true, false, false]),
        (&[b"LT", b"XX"], [false, false, false, true]),
        (&[b"gt", b"XX", b"GT"], [false, true, false, false]),
        (&[b"NX", b"nx"], [true, false, false, false]),
    ];
    for (options, expected) in cases {
        for command in [b"PEXPIRE".as_slice(), b"EXPIRE"] {
            let amount = if command == b"PEXPIRE" {
                b"2000".as_slice()
            } else {
                b"2"
            };
            let mut args = vec![command, b"k", amount];
            args.extend_from_slice(options);
            let mut store = Store::new();
            store.manual_clock(100, 0);
            integer(&mut store, &args, 0);
            for (previous, applies) in
                [None, Some(b"1000".as_slice()), Some(b"2000"), Some(b"3000")]
                    .into_iter()
                    .zip(expected)
            {
                send(&mut store, &[b"SET", b"k", b"bytes"]);
                if let Some(previous) = previous {
                    integer(&mut store, &[b"PEXPIRE", b"k", previous], 1);
                }
                integer(&mut store, &args, i64::from(*applies));
                let remaining = if *applies {
                    2000
                } else {
                    previous.map_or(-1, |ms| parse_integer(ms).unwrap())
                };
                integer(&mut store, &[b"PTTL", b"k"], remaining);
                assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"bytes"));
                assert_eq!(store.stats().volatile_keys, usize::from(remaining > 0));
            }
        }
    }
}

#[test]
fn nonpositive_expiration_removes_only_when_the_condition_matches() {
    let cases: &[(&[&[u8]], bool, bool)] = &[
        (&[], true, true),
        (&[b"NX"], true, false),
        (&[b"XX"], false, true),
        (&[b"GT"], false, false),
        (&[b"LT"], true, true),
        (&[b"XX", b"LT"], false, true),
        (&[b"XX", b"GT"], false, false),
    ];
    for (options, apply_persistent, apply_volatile) in cases {
        for (command, duration) in [
            (b"PEXPIRE".as_slice(), b"-9223372036854775808".as_slice()),
            (b"EXPIRE", b"0"),
        ] {
            let mut args = vec![command, b"k", duration];
            args.extend_from_slice(options);
            for (volatile, deleted) in [(false, *apply_persistent), (true, *apply_volatile)] {
                let mut store = Store::new();
                store.manual_clock(0, 0);
                send(&mut store, &[b"SET", b"k", b"value"]);
                if volatile {
                    integer(&mut store, &[b"PEXPIRE", b"k", b"3"], 1);
                }
                let before = store.stats();
                integer(&mut store, &args, i64::from(deleted));
                integer(
                    &mut store,
                    &[b"PTTL", b"k"],
                    if deleted {
                        -2
                    } else if volatile {
                        3
                    } else {
                        -1
                    },
                );
                let after = store.stats();
                if deleted {
                    integer(&mut store, &args, 0);
                    assert_eq!(store.stats(), after);
                    assert_eq!(
                        (
                            after.expired_keys,
                            after.lazy_expirations,
                            after.successful_deletions
                        ),
                        (1, 0, 0)
                    );
                    assert_eq!(
                        (
                            after.key_count,
                            after.volatile_keys,
                            after.buffer_capacity_bytes()
                        ),
                        (0, 0, 0)
                    );
                    assert_eq!(after.peak_dataset_bytes, before.peak_dataset_bytes);
                } else {
                    assert_eq!(after, before);
                }
            }
        }
    }
}

#[test]
fn persist_returns_one_once_and_never_revives_due_records() {
    let mut store = Store::new();
    let clock = store.manual_clock(0, 0);
    integer(&mut store, &[b"PeRsIsT", b""], 0);
    send(&mut store, &[b"SET", b"", b"value"]);
    integer(&mut store, &[b"PERSIST", b""], 0);
    integer(&mut store, &[b"PEXPIRE", b"", b"10"], 1);
    let before = store.stats();
    integer(&mut store, &[b"PERSIST", b""], 1);
    assert_eq!(store.stats().dataset_bytes(), before.dataset_bytes());
    assert_eq!(
        store.stats().buffer_capacity_bytes(),
        before.buffer_capacity_bytes()
    );
    assert_eq!(store.stats().volatile_keys, 0);
    integer(&mut store, &[b"PERSIST", b""], 0);
    clock.store(11, Relaxed);
    integer(&mut store, &[b"PTTL", b""], -1);
    assert_eq!(send(&mut store, &[b"GET", b""]), bulk(b"value"));

    integer(&mut store, &[b"PEXPIRE", b"", b"10"], 1);
    clock.store(21, Relaxed);
    integer(&mut store, &[b"PERSIST", b""], 0);
    integer(&mut store, &[b"EXPIRE", b"", b"100", b"NX"], 0);
    integer(&mut store, &[b"TTL", b""], -2);
    assert_eq!(store.stats().lazy_expirations, 1);
}

#[test]
fn expiry_assignment_treats_a_due_record_as_missing() {
    let mut store = Store::new();
    let clock = store.manual_clock(9, 0);
    send(&mut store, &[b"SET", b"k", b"old"]);
    integer(&mut store, &[b"PEXPIRE", b"k", b"1"], 1);
    clock.store(10, Relaxed);
    integer(&mut store, &[b"EXPIRE", b"k", b"10", b"NX"], 0);
    integer(&mut store, &[b"PTTL", b"k"], -2);
    integer(&mut store, &[b"PEXPIRE", b"k", b"0"], 0);
    assert_eq!(store.stats().expired_keys, 1);
    assert_eq!(store.stats().lazy_expirations, 1);
}

#[test]
fn expiration_validation_errors_leave_the_store_untouched() {
    let mut store = Store::new();
    let clock = store.manual_clock(10, 1);
    send(&mut store, &[b"SET", b"k", b"v"]);
    integer(&mut store, &[b"PEXPIRE", b"k", b"100"], 1);
    let before = store.stats();
    for args in [
        &[b"TTL".as_slice()][..],
        &[b"PTTL", b"k", b"extra"],
        &[b"PERSIST"],
        &[b"PERSIST", b"k", b"extra"],
        &[b"EXPIRE", b"k"],
        &[b"PEXPIRE"],
    ] {
        assert!(
            matches!(send(&mut store, args), Frame::Error(message) if message.contains("wrong number"))
        );
    }
    for bad in [
        b"".as_slice(),
        b"+1",
        b"01",
        b"-0",
        b" 1",
        b"1.5",
        b"1\0",
        b"\xff",
        b"9223372036854775808",
        b"-9223372036854775809",
    ] {
        assert_error(
            send(&mut store, &[b"PEXPIRE", b"k", bad]),
            "ERR value is not an integer or out of range",
        );
    }
    for options in [
        &[b"NX".as_slice(), b"XX"][..],
        &[b"NX", b"GT"],
        &[b"LT", b"NX"],
        &[b"GT", b"LT", b"XX"],
    ] {
        let mut args = vec![b"EXPIRE".as_slice(), b"k", b"0"];
        args.extend_from_slice(options);
        assert!(
            matches!(send(&mut store, &args), Frame::Error(message) if message.contains("not compatible"))
        );
    }
    for option in [b"wat".as_slice(), b"NX\0", b"\xff\r\n"] {
        assert_error(
            send(&mut store, &[b"EXPIRE", b"k", b"0", option]),
            "ERR unsupported expiration option",
        );
    }
    assert_error(
        execute(
            Frame::Array(vec![bulk(b"PEXPIRE"), bulk(b"k"), Frame::Integer(1)]),
            &mut store,
        ),
        "ERR arguments must be bulk strings",
    );
    assert_eq!(store.stats(), before);
    assert_eq!(clock.load(Relaxed), 11);
    integer(&mut store, &[b"PTTL", b"k"], 99);
}

#[test]
fn conversion_and_deadline_overflow_fail_before_any_cleanup() {
    let mut store = Store::new();
    let clock = store.manual_clock(1, 0);
    send(&mut store, &[b"SET", b"k", b"v"]);
    let before = store.stats();
    for n in [b"9223372036854776".as_slice(), b"-9223372036854776"] {
        assert_error(
            send(&mut store, &[b"EXPIRE", b"k", n]),
            "ERR invalid expire time in 'expire' command",
        );
    }
    for key in [b"k".as_slice(), b"missing"] {
        assert_error(
            send(&mut store, &[b"PEXPIRE", key, b"9223372036854775807"]),
            "ERR invalid expire time in 'pexpire' command",
        );
    }
    assert_eq!(store.stats(), before);
    integer(&mut store, &[b"PEXPIRE", b"k", b"9223372036854775806"], 1);
    integer(&mut store, &[b"PTTL", b"k"], i64::MAX - 1);
    integer(&mut store, &[b"TTL", b"k"], 9_223_372_036_854_776);
    integer(&mut store, &[b"PEXPIRE", b"k", b"1"], 1);
    clock.store(2, Relaxed);
    let before = store.stats();
    assert_error(
        send(&mut store, &[b"PEXPIRE", b"k", b"9223372036854775807"]),
        "ERR invalid expire time in 'pexpire' command",
    );
    assert_eq!(store.stats(), before);
    integer(&mut store, &[b"TTL", b"k"], -2);
}

#[test]
fn each_command_observes_one_time_and_clock_failure_is_explicit() {
    let mut store = Store::new();
    let clock = store.manual_clock(50, 1);
    send(&mut store, &[b"SET", b"k", b"v"]);
    integer(&mut store, &[b"EXPIRE", b"k", b"1"], 1);
    integer(&mut store, &[b"PEXPIRE", b"k", b"1000", b"GT"], 1);
    integer(&mut store, &[b"TTL", b"k"], 1);
    integer(&mut store, &[b"PTTL", b"k"], 998);
    integer(&mut store, &[b"PERSIST", b"k"], 1);
    assert_eq!(clock.load(Relaxed), 55);

    store.manual_clock(u64::MAX - 1, 1);
    assert_error(
        send(&mut store, &[b"PEXPIRE", b"k", b"0"]),
        "ERR expiration clock unavailable",
    );
    store.manual_clock(0, 0);
    integer(&mut store, &[b"PEXPIRE", b"k", b"20"], 1);
    store.manual_clock(u64::MAX, 1);
    let before = store.stats();
    for args in [
        &[b"EXPIRE".as_slice(), b"k", b"0"][..],
        &[b"PEXPIRE", b"k", b"0"],
        &[b"TTL", b"k"],
        &[b"PTTL", b"k"],
        &[b"PERSIST", b"k"],
    ] {
        assert_error(send(&mut store, args), "ERR expiration clock unavailable");
        assert_eq!(store.stats(), before);
    }
    store.manual_clock(0, 0);
    integer(&mut store, &[b"PTTL", b"k"], 20);
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"v"));
}
