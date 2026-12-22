use ferrumdb::storage::{StorageError, StorageStats, Store, Value};

fn reserved(bytes: &[u8], spare: usize) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(bytes.len() + spare);
    buffer.extend_from_slice(bytes);
    buffer
}

fn string(bytes: &[u8]) -> Value {
    Value::String(bytes.to_vec())
}

// Failed lookups through the entry API may have changed the table capacity.
fn assert_except_map_capacity(store: &Store, mut expected: StorageStats) {
    let actual = store.stats();
    assert!(actual.map_capacity >= actual.key_count);
    expected.map_capacity = actual.map_capacity;
    assert_eq!(actual, expected);
}

#[test]
fn snapshots_are_detached_and_stores_have_independent_histories() {
    let mut store = Store::new();
    let other = Store::default();
    let initial = store.stats();
    assert_eq!(initial, StorageStats::default());
    assert_eq!(initial, other.stats());
    store.set(b"key".to_vec(), string(b"data"));
    let written = store.stats();
    store.clear();
    assert_eq!(written.key_count, 1);
    assert_eq!(written.dataset_bytes(), 7);
    assert_eq!(written.successful_deletions, 0);
    assert_eq!(store.stats().peak_dataset_bytes, 7);
    assert_eq!(other.stats(), initial);
    assert_eq!(initial.peak_dataset_bytes, 0);
}

#[test]
fn empty_buffers_can_retain_capacity_without_logical_bytes() {
    let mut store = Store::new();
    let key = reserved(b"", 23);
    let value = reserved(b"", 71);
    let capacity = key.capacity() + value.capacity();
    store.set(key, Value::String(value));
    let s = store.stats();
    assert_eq!(s.key_count, 1);
    assert_eq!(s.dataset_bytes(), 0);
    assert_eq!(s.peak_dataset_bytes, 0);
    assert_eq!(s.buffer_capacity_bytes(), capacity);
    assert_eq!(s.spare_capacity_bytes(), capacity);
}

#[test]
fn equal_key_overwrites_retain_the_original_key_capacity() {
    let mut store = Store::new();
    let bytes = b"\xff\0\r\n";
    let key = reserved(bytes, 48);
    let retained = key.capacity();
    store.set(key, string(b"x"));

    for (i, payload) in [b"longer".as_slice(), b"a", b"a"].into_iter().enumerate() {
        let replacement = reserved(bytes, 512 + i);
        assert_ne!(replacement.capacity(), retained);
        let value = reserved(payload, 10 + i);
        let capacity = value.capacity();
        let previous = store.set(replacement, Value::String(value));
        let s = store.stats();
        assert_eq!(s.key_count, 1);
        assert_eq!(s.key_bytes, bytes.len());
        assert_eq!(s.key_capacity_bytes, retained);
        assert_eq!(s.value_bytes, payload.len());
        assert_eq!(s.value_capacity_bytes, capacity);
        assert_eq!(s.peak_dataset_bytes, bytes.len() + 6);
        assert_eq!(s.successful_writes, i as u64 + 2);
        assert!(previous.is_some());
    }
}

#[test]
fn conditional_rejections_change_only_the_rejection_counter_of_the_dataset() {
    let mut store = Store::new();
    let key = reserved(b"k", 31);
    let capacity = key.capacity();
    assert!(store.set_if_absent(key, string(b"first")));
    let mut expected = store.stats();
    assert_eq!(expected.successful_writes, 1);
    assert_eq!(expected.peak_dataset_bytes, 6);
    assert_eq!(expected.key_capacity_bytes, capacity);

    assert!(!store.set_if_absent(reserved(b"k", 300), string(&[7; 500])));
    expected.rejected_conditional_writes += 1;
    assert_except_map_capacity(&store, expected);
    assert!(!store.set_if_present(b"missing".to_vec(), string(b"x")));
    expected.rejected_conditional_writes += 1;
    assert_except_map_capacity(&store, expected);

    let value = reserved(b"new", 64);
    expected.value_capacity_bytes = value.capacity();
    expected.value_bytes = 3;
    expected.successful_writes += 1;
    assert!(store.set_if_present(reserved(b"k", 100), Value::String(value)));
    assert_except_map_capacity(&store, expected);
}

#[test]
fn removed_allocations_belong_to_the_caller_and_missing_deletes_do_nothing() {
    let mut store = Store::new();
    store.set(
        reserved(b"k", 256),
        Value::String(reserved(b"payload", 512)),
    );
    let removed = store.delete(b"k");
    let after = store.stats();
    assert_eq!(after.key_count, 0);
    assert_eq!(after.buffer_capacity_bytes(), 0);
    assert_eq!(after.dataset_bytes(), 0);
    assert_eq!(after.peak_dataset_bytes, 8);
    assert_eq!(after.successful_deletions, 1);
    assert_eq!(store.delete(b"k"), None);
    assert_eq!(store.stats(), after);
    assert_eq!(removed, Some(string(b"payload")));
}

#[test]
fn batch_counts_pairs_but_peak_only_observes_completed_operations() {
    let mut store = Store::new();
    let first = reserved(b"a", 20);
    let other = reserved(b"b", 30);
    let capacity = first.capacity() + other.capacity();
    store.mset(vec![
        (first, string(&[1; 4096])),
        (other, string(b"12")),
        (reserved(b"a", 1024), string(b"3")),
    ]);
    let s = store.stats();
    assert_eq!((s.key_count, s.key_bytes, s.value_bytes), (2, 2, 3));
    assert_eq!(s.key_capacity_bytes, capacity);
    assert_eq!(s.peak_dataset_bytes, 5);
    assert_eq!(s.successful_writes, 3);

    store.mset(vec![
        (vec![b'a'], string(b"longer")),
        (vec![b'b'], string(b"")),
    ]);
    let s = store.stats();
    assert_eq!(s.key_capacity_bytes, capacity);
    assert_eq!(s.successful_writes, 5);
    assert_eq!(s.peak_dataset_bytes, 8);
    store.mset(vec![]);
    assert_eq!(store.stats(), s);
    assert_eq!(store.delete_many(&[b"a", b"a", b"missing", b"b"]), 2);
    let end = store.stats();
    assert_eq!(end.successful_deletions, 2);
    assert_eq!(end.peak_dataset_bytes, 8);
    assert_eq!(end.buffer_capacity_bytes(), 0);
}

#[test]
fn decimal_width_and_sign_changes_track_actual_encoded_buffers() {
    let mut store = Store::new();
    let key = reserved(b"n", 33);
    let capacity = key.capacity();
    assert_eq!(store.incr_by(key, 9), Ok(9));
    let mut peak = 2;
    for (i, (delta, expected)) in [
        (1, "10"),
        (89, "99"),
        (1, "100"),
        (-1, "99"),
        (-99, "0"),
        (-1, "-1"),
        (1, "0"),
        (-10, "-10"),
        (1, "-9"),
        (0, "-9"),
    ]
    .into_iter()
    .enumerate()
    {
        let k = reserved(b"n", i);
        let result = match delta {
            1 => store.incr(k),
            -1 => store.decr(k),
            n if n < 0 => store.decr_by(k, -n),
            n => store.incr_by(k, n),
        };
        assert_eq!(result, Ok(expected.parse().unwrap()));
        let s = store.stats();
        let Some(Value::String(bytes)) = store.get(b"n") else {
            panic!("missing counter")
        };
        assert_eq!(bytes, expected.as_bytes());
        assert_eq!(s.key_capacity_bytes, capacity);
        assert_eq!(s.value_capacity_bytes, bytes.capacity());
        assert_eq!(s.value_bytes, expected.len());
        peak = peak.max(1 + expected.len());
        assert_eq!(s.peak_dataset_bytes, peak);
        assert_eq!(s.successful_writes, i as u64 + 2);
    }
}

#[test]
fn failed_arithmetic_counts_once_without_changing_retained_data() {
    let mut store = Store::new();
    let mut expected = store.stats();
    assert_eq!(
        store.decr_by(vec![], i64::MIN),
        Err(StorageError::IntegerOverflow)
    );
    expected.failed_mutations += 1;
    assert_except_map_capacity(&store, expected);
    for (text, amount, error) in [
        ("01", 1, StorageError::InvalidInteger),
        ("9223372036854775807", 1, StorageError::IntegerOverflow),
        ("-9223372036854775808", -1, StorageError::IntegerOverflow),
    ] {
        store.set(vec![], Value::String(reserved(text.as_bytes(), 64)));
        expected = store.stats();
        assert_eq!(store.incr_by(reserved(b"", 120), amount), Err(error));
        expected.failed_mutations += 1;
        assert_except_map_capacity(&store, expected);
        assert_eq!(store.get(b""), Some(&string(text.as_bytes())));
    }
    assert_eq!(store.stats().failed_mutations, 4);
}

#[test]
fn append_counts_empty_writes_spare_space_and_real_growth() {
    let mut store = Store::new();
    let key = reserved(b"\xff", 21);
    let key_capacity = key.capacity();
    let first = reserved(b"", 32);
    let capacity = first.capacity();
    assert_eq!(store.append(key, first), Ok(0));
    assert_eq!(store.stats().value_capacity_bytes, capacity);
    assert_eq!(store.append(vec![255], b"\0\xff\r\n".to_vec()), Ok(4));
    assert_eq!(store.stats().value_capacity_bytes, capacity);
    assert_eq!(store.append(vec![255], vec![]), Ok(4));
    let len = capacity + 4;
    assert_eq!(store.append(vec![255], vec![7; capacity]), Ok(len));
    let s = store.stats();
    let Some(Value::String(bytes)) = store.get(&[255]) else {
        panic!("missing payload")
    };
    assert_eq!(s.value_capacity_bytes, bytes.capacity());
    assert!(s.value_capacity_bytes > capacity);
    assert_eq!(s.key_capacity_bytes, key_capacity);
    assert_eq!(s.value_bytes, len);
    assert_eq!(s.peak_dataset_bytes, len + 1);
    assert_eq!(s.successful_writes, 4);
}

#[test]
fn reads_and_empty_deletes_leave_all_counters_unchanged() {
    let mut store = Store::new();
    store.set(b"k".to_vec(), string(b"abc"));
    let before = store.stats();
    assert_eq!(store.get(b"k"), Some(&string(b"abc")));
    assert_eq!(store.mget(&[b"k", b"x"]), [Some(&string(b"abc")), None]);
    assert_eq!(store.exists(&[b"k", b"k"]), 2);
    assert!(store.contains_key(b"k"));
    assert_eq!(store.strlen(b"k"), 3);
    assert_eq!(store.len(), 1);
    assert!(!store.is_empty());
    assert_eq!(store.delete_many(&[]), 0);
    assert_eq!(store.stats(), before);
}

#[test]
fn clear_preserves_peak_and_all_event_counts_then_allows_reuse() {
    let mut store = Store::new();
    store.mset(vec![(vec![], string(b"abc")), (vec![0], string(b"x"))]);
    assert!(!store.set_if_absent(vec![], string(b"ignored")));
    assert!(store.incr(vec![]).is_err());
    store.clear();
    let empty = StorageStats {
        peak_dataset_bytes: 5,
        successful_writes: 2,
        successful_deletions: 2,
        rejected_conditional_writes: 1,
        failed_mutations: 1,
        ..StorageStats::default()
    };
    assert_except_map_capacity(&store, empty);
    store.clear();
    assert_except_map_capacity(&store, empty);
    store.set(vec![], string(b"1"));
    let s = store.stats();
    assert_eq!(s.successful_writes, 3);
    assert_eq!(s.successful_deletions, 2);
    assert_eq!(s.peak_dataset_bytes, 5);
    assert_eq!(s.dataset_bytes(), 1);
}
