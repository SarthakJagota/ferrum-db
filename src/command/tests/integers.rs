use super::*;

const MIN: &[u8] = b"-9223372036854775808";
const MAX: &[u8] = b"9223372036854775807";
const INVALID: &[u8] = b"-ERR value is not an integer or out of range\r\n";
const OVERFLOW: &[u8] = b"-ERR increment or decrement would overflow\r\n";
const MIN_DECREMENT: &[u8] = b"-ERR decrement would overflow\r\n";

fn check(store: &mut Store, parts: &[&[u8]], wire: &[u8]) {
    let reply = send(store, parts);
    let mut encoded = Vec::new();
    encode(&reply, &mut encoded).unwrap();
    assert_eq!(encoded, wire);
    assert_eq!(decode(wire), Ok(Some((reply, wire.len()))));
}

#[test]
fn missing_keys_start_at_zero_and_retain_canonical_strings() {
    let mut store = Store::new();
    let binary = b"\0\xff\r\n";
    check(&mut store, &[b"iNcR", b""], b":1\r\n");
    check(&mut store, &[b"INCR", b""], b":2\r\n");
    check(&mut store, &[b"GET", b""], b"$1\r\n2\r\n");
    check(&mut store, &[b"dEcR", binary], b":-1\r\n");
    check(&mut store, &[b"inCrBy", b"a", b"0"], b":0\r\n");
    check(&mut store, &[b"deCrBy", b"b", b"-7"], b":7\r\n");
    check(&mut store, &[b"EXISTS", b"", binary, b"a", b"b"], b":4\r\n");
    check(
        &mut store,
        &[b"MGET", b"", binary, b"a", b"b", b"missing"],
        b"*5\r\n$1\r\n2\r\n$2\r\n-1\r\n$1\r\n0\r\n$1\r\n7\r\n$-1\r\n",
    );
    assert_eq!(store.stats().successful_writes, 5);
}

#[test]
fn signed_operands_cross_zero_and_zero_is_a_write() {
    let mut store = Store::new();
    check(&mut store, &[b"SET", b"k", b"100"], b"+OK\r\n");
    check(&mut store, &[b"INCRBY", b"k", b"25"], b":125\r\n");
    check(&mut store, &[b"INCRBY", b"k", b"-50"], b":75\r\n");
    check(&mut store, &[b"DECRBY", b"k", b"80"], b":-5\r\n");
    check(&mut store, &[b"DECRBY", b"k", b"0"], b":-5\r\n");
    check(&mut store, &[b"INCR", b"k"], b":-4\r\n");
    check(&mut store, &[b"DECRBY", b"k", b"-4"], b":0\r\n");
    check(&mut store, &[b"GET", b"k"], b"$1\r\n0\r\n");
    assert_eq!(store.stats().successful_writes, 7);
}

#[test]
fn arithmetic_observes_batch_conditional_and_delete_results() {
    let mut store = Store::new();
    check(&mut store, &[b"MSET", b"k", b"-2", b"a", b"7"], b"+OK\r\n");
    check(&mut store, &[b"DECR", b"k"], b":-3\r\n");
    check(&mut store, &[b"SET", b"k", b"8", b"NX"], b"$-1\r\n");
    check(&mut store, &[b"INCR", b"k"], b":-2\r\n");
    check(&mut store, &[b"SET", b"a", b"4", b"XX"], b"+OK\r\n");
    check(&mut store, &[b"DECRBY", b"a", b"6"], b":-2\r\n");
    check(&mut store, &[b"DEL", b"k"], b":1\r\n");
    check(&mut store, &[b"INCR", b"k"], b":1\r\n");
    check(
        &mut store,
        &[b"MGET", b"a", b"k"],
        b"*2\r\n$2\r\n-2\r\n$1\r\n1\r\n",
    );
}

#[test]
fn full_range_operands_work_on_missing_keys() {
    let mut store = Store::new();
    check(
        &mut store,
        &[b"INCRBY", b"a", MAX],
        b":9223372036854775807\r\n",
    );
    check(
        &mut store,
        &[b"INCRBY", b"b", MIN],
        b":-9223372036854775808\r\n",
    );
    check(
        &mut store,
        &[b"DECRBY", b"c", MAX],
        b":-9223372036854775807\r\n",
    );
    check(
        &mut store,
        &[b"GET", b"b"],
        b"$20\r\n-9223372036854775808\r\n",
    );
    check(&mut store, &[b"INCRBY", b"a", MIN], b":-1\r\n");
}

#[test]
fn decrby_minimum_rejection_precedes_lookup_even_when_subtraction_would_fit() {
    for initial in [
        None,
        Some(MIN),
        Some(b"-1"),
        Some(b"not a number"),
        Some(MAX),
    ] {
        let mut store = Store::new();
        if let Some(bytes) = initial {
            check(&mut store, &[b"SET", b"k", bytes], b"+OK\r\n");
        }
        let before = store.stats();
        check(&mut store, &[b"DECRBY", b"k", MIN], MIN_DECREMENT);
        assert_eq!(store.stats(), before);
        assert_eq!(
            send(&mut store, &[b"GET", b"k"]),
            initial.map_or(Frame::NullBulkString, bulk)
        );
    }
}

// Only a failed storage operation counts as a failed mutation. HashMap::entry
// can reserve buckets, but all retained key/value buffers must be unchanged.
fn storage_failure(store: &mut Store, parts: &[&[u8]], error: &[u8]) {
    let old = send(store, &[b"GET", parts[1]]);
    let mut expected = store.stats();
    check(store, parts, error);
    expected.failed_mutations += 1;
    expected.map_capacity = store.stats().map_capacity;
    assert_eq!(store.stats(), expected);
    assert_eq!(send(store, &[b"GET", parts[1]]), old);
}

#[test]
fn exact_endpoints_succeed_and_overflow_in_both_directions_preserves_state() {
    let mut store = Store::new();
    check(&mut store, &[b"SET", b"other", b"\xff"], b"+OK\r\n");
    check(
        &mut store,
        &[b"SET", b"k", b"9223372036854775806"],
        b"+OK\r\n",
    );
    check(&mut store, &[b"INCR", b"k"], b":9223372036854775807\r\n");
    storage_failure(&mut store, &[b"INCR", b"k"], OVERFLOW);
    storage_failure(&mut store, &[b"INCRBY", b"k", b"2"], OVERFLOW);
    storage_failure(&mut store, &[b"DECRBY", b"k", b"-1"], OVERFLOW);
    check(&mut store, &[b"DECR", b"k"], b":9223372036854775806\r\n");
    check(
        &mut store,
        &[b"SET", b"k", b"-9223372036854775807"],
        b"+OK\r\n",
    );
    check(&mut store, &[b"DECR", b"k"], b":-9223372036854775808\r\n");
    storage_failure(&mut store, &[b"DECR", b"k"], OVERFLOW);
    storage_failure(&mut store, &[b"INCRBY", b"k", b"-2"], OVERFLOW);
    storage_failure(&mut store, &[b"DECRBY", b"k", b"1"], OVERFLOW);
    check(&mut store, &[b"INCR", b"k"], b":-9223372036854775807\r\n");
    check(&mut store, &[b"GET", b"other"], b"$1\r\n\xff\r\n");
}

#[test]
fn invalid_operands_and_stored_bytes_have_different_accounting() {
    let long = vec![b'9'; 65_536];
    let invalid: &[&[u8]] = &[
        b"",
        b"+1",
        b"01",
        b"00",
        b"-0",
        b"-01",
        b"-",
        b"1.0",
        b"1e3",
        b" 1",
        b"1 ",
        b"\t1",
        b"1\r\n",
        b"1\0",
        b"1\xff",
        "２".as_bytes(),
        b"9223372036854775808",
        b"-9223372036854775809",
        &long,
    ];
    let mut store = Store::new();
    check(&mut store, &[b"SET", b"k", b"42"], b"+OK\r\n");
    for bytes in invalid {
        check(&mut store, &[b"SET", b"bad", bytes], b"+OK\r\n");
        for command in [b"INCRBY", b"DECRBY"] {
            let before = store.stats();
            for key in [b"k".as_slice(), b"missing", b"bad"] {
                check(&mut store, &[command, key, bytes], INVALID);
            }
            assert_eq!(store.stats(), before);
            storage_failure(&mut store, &[command, b"bad", b"0"], INVALID);
        }
        for command in [b"INCR", b"DECR"] {
            storage_failure(&mut store, &[command, b"bad"], INVALID);
        }
    }
    check(&mut store, &[b"GET", b"missing"], b"$-1\r\n");
    check(&mut store, &[b"INCR", b"k"], b":43\r\n");
}

#[test]
fn arity_and_type_errors_do_not_reach_storage() {
    let mut store = Store::new();
    check(&mut store, &[b"SET", b"k", b"1"], b"+OK\r\n");
    let before = store.stats();
    for (name, arity) in [("incr", 1), ("decr", 1), ("incrby", 2), ("decrby", 2)] {
        let upper = name.to_ascii_uppercase();
        let args = [upper.as_bytes(), b"k", b"bad", b"extra"];
        let error = format!("-ERR wrong number of arguments for '{name}' command\r\n");
        for count in 0..=3 {
            if count != arity {
                check(&mut store, &args[..=count], error.as_bytes());
            }
        }
        for index in 1..=arity {
            let mut frames: Vec<_> = args[..=arity].iter().map(|item| bulk(item)).collect();
            frames[index] = Frame::Integer(1);
            assert_error(
                execute(Frame::Array(frames), &mut store),
                "ERR arguments must be bulk strings",
            );
        }
        assert_eq!(store.stats(), before);
        check(&mut store, &[b"GET", b"k"], b"$1\r\n1\r\n");
    }
}

#[test]
fn each_update_accounts_once_for_replaced_bytes_and_peak() {
    let mut store = Store::new();
    for (i, (amount, result, peak)) in [
        ("9", "9", 2),
        ("1", "10", 3),
        ("-110", "-100", 5),
        ("100", "0", 5),
        ("0", "0", 5),
    ]
    .into_iter()
    .enumerate()
    {
        let reply = format!(":{result}\r\n");
        check(
            &mut store,
            &[b"INCRBY", b"k", amount.as_bytes()],
            reply.as_bytes(),
        );
        let Some(Value::String(bytes)) = store.get(b"k") else {
            panic!("missing counter")
        };
        assert_eq!(bytes, result.as_bytes());
        let stats = store.stats();
        assert_eq!(stats.key_count, 1);
        assert_eq!(stats.key_bytes, 1);
        assert_eq!(stats.value_bytes, result.len());
        assert_eq!(stats.value_capacity_bytes, bytes.capacity());
        assert_eq!(stats.peak_dataset_bytes, peak);
        assert_eq!(stats.successful_writes, i as u64 + 1);
        assert_eq!(stats.failed_mutations, 0);
    }
}
