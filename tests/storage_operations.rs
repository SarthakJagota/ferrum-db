use StorageError::{IntegerOverflow, InvalidInteger};
use ferrumdb::storage::{StorageError, Store, Value};

fn string(bytes: &[u8]) -> Value {
    Value::String(bytes.to_vec())
}

#[test]
fn conditional_writes_report_success_and_preserve_failed_conditions() {
    for key in [b"".as_slice(), b"\xff\0\r\n"] {
        let mut store = Store::new();
        assert!(!store.set_if_present(key.to_vec(), string(b"ignored")));
        assert_eq!(store.len(), 0);
        assert_eq!(store.get(key), None);
        assert!(store.set_if_absent(key.to_vec(), string(b"\xff\0")));
        assert_eq!(store.len(), 1);
        assert!(!store.set_if_absent(key.to_vec(), string(b"ignored")));
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(key), Some(&string(b"\xff\0")));
        assert!(store.set_if_present(key.to_vec(), string(b"")));
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(key), Some(&string(b"")));
        assert!(store.set_if_present(key.to_vec(), string(b"")));
        assert_eq!(store.len(), 1);
        assert_eq!(store.delete_many(&[key, key]), 1);
        assert!(store.is_empty());
    }
}

#[test]
fn ordered_batch_preserves_empty_values_misses_duplicates_and_neighbors() {
    let mut store = Store::new();
    store.set(b"other".to_vec(), string(b"safe"));
    store.set(b"a".to_vec(), string(b"before"));
    store.mset(vec![
        (b"a".to_vec(), string(b"first")),
        (vec![], string(b"")),
        (vec![255, 0], string(b"\xff\r\n")),
        (b"a".to_vec(), string(b"last")),
    ]);
    assert_eq!(store.len(), 4);
    let results = store.mget(&[b"a", b"missing", b"", b"\xff\0", b"a"]);
    assert_eq!(
        results,
        [
            Some(&string(b"last")),
            None,
            Some(&string(b"")),
            Some(&string(b"\xff\r\n")),
            Some(&string(b"last"))
        ]
    );
    assert!(std::ptr::eq(results[0].unwrap(), results[4].unwrap()));
    assert_eq!(store.get(b"other"), Some(&string(b"safe")));
}

#[test]
fn exists_counts_occurrences_and_delete_counts_removals() {
    let mut store = Store::new();
    for k in [b"a", b"b", b"c"] {
        assert!(store.set_if_absent(k.to_vec(), string(k)));
    }
    let keys: &[&[u8]] = &[b"a", b"a", b"missing", b"b"];
    assert_eq!(store.exists(keys), 3);
    assert_eq!(store.len(), 3);
    assert_eq!(store.delete_many(keys), 2);
    assert_eq!(store.delete_many(keys), 0);
    assert_eq!(store.exists(keys), 0);
    assert_eq!(store.len(), 1);
    assert_eq!(store.get(b"c"), Some(&string(b"c")));
}

#[test]
fn empty_batches_leave_the_store_unchanged() {
    let mut store = Store::new();
    store.set(vec![], string(b"unchanged"));
    store.mset(vec![]);
    assert_eq!(store.exists(&[]), 0);
    assert_eq!(store.delete_many(&[]), 0);
    assert!(store.mget(&[]).is_empty());
    assert_eq!(store.len(), 1);
    assert_eq!(store.get(b""), Some(&string(b"unchanged")));
}

#[test]
fn signed_arithmetic_starts_at_zero_and_stores_canonical_bytes() {
    let mut store = Store::new();
    assert_eq!(store.incr(vec![0]), Ok(1));
    assert_eq!(store.decr(vec![1]), Ok(-1));
    assert_eq!(store.incr_by(vec![2], 0), Ok(0));
    assert_eq!(store.get(&[2]), Some(&string(b"0")));
    assert_eq!(store.incr_by(vec![1], -41), Ok(-42));
    assert_eq!(store.get(&[1]), Some(&string(b"-42")));
    assert_eq!(store.decr_by(vec![1], -42), Ok(0));
    assert_eq!(store.get(&[1]), Some(&string(b"0")));
    store.set(vec![0], string(b"41"));
    assert_eq!(store.incr(vec![0]), Ok(42));
    assert_eq!(store.get(&[0]), Some(&string(b"42")));
    assert_eq!(store.len(), 3);
}

#[test]
fn subtracting_the_minimum_operand_depends_on_the_result() {
    let mut store = Store::new();
    assert_eq!(store.decr_by(vec![], i64::MIN), Err(IntegerOverflow));
    assert!(!store.contains_key(b""));
    assert_eq!(store.len(), 0);
    assert_eq!(store.incr_by(vec![], i64::MIN), Ok(i64::MIN));
    assert_eq!(store.decr_by(vec![], i64::MIN), Ok(0));
    assert_eq!(store.decr(vec![]), Ok(-1));
    assert_eq!(store.decr_by(vec![], i64::MIN), Ok(i64::MAX));
    assert_eq!(store.get(b""), Some(&string(b"9223372036854775807")));
}

#[test]
fn overflow_and_underflow_preserve_both_keys() {
    let mut store = Store::new();
    let max = b"9223372036854775807";
    let min = b"-9223372036854775808";
    store.mset(vec![(vec![0], string(max)), (vec![1], string(min))]);
    assert_eq!(store.incr(vec![0]), Err(IntegerOverflow));
    assert_eq!(store.decr_by(vec![0], -1), Err(IntegerOverflow));
    assert_eq!(store.decr(vec![1]), Err(IntegerOverflow));
    assert_eq!(store.incr_by(vec![1], -1), Err(IntegerOverflow));
    assert_eq!(store.get(&[0]), Some(&string(max)));
    assert_eq!(store.get(&[1]), Some(&string(min)));
    assert_eq!(store.len(), 2);
}

#[test]
fn invalid_stored_integers_are_rejected_without_normalization() {
    let mut store = Store::new();
    let invalid: &[&[u8]] = &[
        b"",
        b"+1",
        b"01",
        b"00",
        b"-0",
        b"-01",
        b"-",
        b"1.5",
        b"1e3",
        b" 1",
        b"1 ",
        b"\t1",
        b"1\r\n",
        b"1\0",
        "１２".as_bytes(),
        b"1\xff",
        b"9223372036854775808",
        b"-9223372036854775809",
        &[b'9'; 128],
    ];
    for &bytes in invalid {
        store.set(vec![], string(bytes));
        assert_eq!(store.incr(vec![]), Err(InvalidInteger), "{bytes:?}");
        assert_eq!(store.decr_by(vec![], 0), Err(InvalidInteger), "{bytes:?}");
        assert_eq!(store.get(b""), Some(&string(bytes)));
        assert_eq!(store.len(), 1);
    }
}

#[test]
fn append_and_strlen_count_exact_binary_bytes() {
    let mut store = Store::new();
    let key = b"\0\xff";
    assert_eq!(store.strlen(key), 0);
    assert!(!store.contains_key(key));
    assert_eq!(store.append(key.to_vec(), vec![]), Ok(0));
    assert!(store.contains_key(key));
    assert_eq!(store.strlen(key), 0);
    assert_eq!(store.append(key.to_vec(), "é".as_bytes().to_vec()), Ok(2));
    assert_eq!(store.strlen(key), 2);
    assert_eq!(store.append(key.to_vec(), b"\r\n\0\xff".to_vec()), Ok(6));
    assert_eq!(store.append(key.to_vec(), vec![]), Ok(6));
    assert_eq!(store.strlen(key), 6);
    assert_eq!(store.get(key), Some(&string(b"\xc3\xa9\r\n\0\xff")));
}

#[test]
fn large_append_preserves_the_entire_prefix_and_suffix() {
    let mut store = Store::new();
    let size = 1024 * 1024;
    store.set(vec![], Value::String(vec![0xff; size]));
    assert_eq!(store.append(vec![], vec![0; size]), Ok(2 * size));
    assert_eq!(store.strlen(b""), 2 * size);
    let Some(Value::String(data)) = store.get(b"") else {
        panic!("missing string")
    };
    assert!(data[..size].iter().all(|&b| b == 0xff));
    assert!(data[size..].iter().all(|&b| b == 0));
}

#[test]
fn appended_integer_can_become_invalid_without_losing_its_bytes() {
    let mut store = Store::new();
    assert_eq!(store.incr(vec![]), Ok(1));
    assert_eq!(store.append(vec![], vec![b'2']), Ok(2));
    assert_eq!(store.incr(vec![]), Ok(13));
    assert_eq!(store.append(vec![], vec![0]), Ok(3));
    assert_eq!(store.incr(vec![]), Err(InvalidInteger));
    assert_eq!(store.get(b""), Some(&string(b"13\0")));
}

#[test]
fn clear_resets_every_operation_to_missing_key_semantics() {
    let mut store = Store::new();
    store.mset((0..6).map(|i| (vec![i], string(b"invalid"))).collect());
    store.clear();
    assert_eq!(store.mget(&[&[0]]), [None]);
    assert_eq!(store.exists(&[&[0]]), 0);
    assert_eq!(store.delete_many(&[&[0]]), 0);
    assert!(!store.set_if_present(vec![0], string(b"x")));
    assert!(store.set_if_absent(vec![0], string(b"y")));
    assert_eq!(store.incr(vec![1]), Ok(1));
    assert_eq!(store.decr(vec![2]), Ok(-1));
    assert_eq!(store.incr_by(vec![3], 3), Ok(3));
    assert_eq!(store.decr_by(vec![4], 4), Ok(-4));
    assert_eq!(store.strlen(&[5]), 0);
    assert_eq!(store.append(vec![5], vec![1]), Ok(1));
    store.mset(vec![(vec![0], string(b"z"))]);
    assert_eq!(store.mget(&[&[0]]), [Some(&string(b"z"))]);
    assert_eq!(store.len(), 6);
}
