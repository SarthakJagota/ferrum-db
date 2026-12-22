use super::*;

const TOO_LARGE: &str = "ERR string exceeds configured limit";

fn check(store: &mut Store, parts: &[&[u8]], expected: &[u8]) {
    let reply = send(store, parts);
    let mut encoded = Vec::new();
    encode(&reply, &mut encoded).unwrap();
    assert_eq!(encoded, expected);
    assert_eq!(decode(expected), Ok(Some((reply, expected.len()))));
}

#[test]
fn empty_append_creates_a_key_and_each_append_counts_once() {
    let mut store = Store::new();
    check(&mut store, &[b"sTrLeN", b""], b":0\r\n");
    check(&mut store, &[b"dBsIzE"], b":0\r\n");
    check(&mut store, &[b"ApPeNd", b"", b""], b":0\r\n");
    check(&mut store, &[b"GET", b""], b"$0\r\n\r\n");
    check(&mut store, &[b"DBSIZE"], b":1\r\n");
    check(&mut store, &[b"STRLEN", b""], b":0\r\n");
    check(&mut store, &[b"APPEND", b"", b"Rust"], b":4\r\n");
    check(&mut store, &[b"APPEND", b"", b""], b":4\r\n");
    check(&mut store, &[b"GET", b""], b"$4\r\nRust\r\n");
    assert_eq!(store.stats().successful_writes, 3);
}

#[test]
fn strlen_measures_bytes_across_binary_appends_overwrites_and_deletion() {
    let mut store = Store::new();
    let key = b"\xff\0\r\n";
    check(&mut store, &[b"SET", key, "é".as_bytes()], b"+OK\r\n");
    check(&mut store, &[b"STRLEN", key], b":2\r\n");
    check(&mut store, &[b"APPEND", key, "🦀".as_bytes()], b":6\r\n");
    check(&mut store, &[b"APPEND", key, b"\0\xff\r\n"], b":10\r\n");
    let before = store.stats();
    check(&mut store, &[b"STRLEN", key], b":10\r\n");
    check(&mut store, &[b"DBSIZE"], b":1\r\n");
    check(&mut store, &[b"STRLEN", b"other"], b":0\r\n");
    check(
        &mut store,
        &[b"MGET", key, b"other"],
        b"*2\r\n$10\r\n\xc3\xa9\xf0\x9f\xa6\x80\0\xff\r\n\r\n$-1\r\n",
    );
    assert_eq!(store.stats(), before);
    check(&mut store, &[b"SET", key, b"hello"], b"+OK\r\n");
    check(&mut store, &[b"STRLEN", key], b":5\r\n");
    check(&mut store, &[b"DEL", key], b":1\r\n");
    check(&mut store, &[b"STRLEN", key], b":0\r\n");
    check(&mut store, &[b"DBSIZE"], b":0\r\n");
}

#[test]
fn dbsize_tracks_distinct_binary_keys_conditions_and_repeated_deletes() {
    let mut store = Store::new();
    check(
        &mut store,
        &[b"MSET", b"k", b"a", b"K", b"b", b"k", b"c"],
        b"+OK\r\n",
    );
    check(&mut store, &[b"DBSIZE"], b":2\r\n");
    check(&mut store, &[b"APPEND", b"k", b"d"], b":2\r\n");
    check(&mut store, &[b"GET", b"k"], b"$2\r\ncd\r\n");
    check(&mut store, &[b"GET", b"K"], b"$1\r\nb\r\n");
    check(&mut store, &[b"SET", b"K", b"overwritten"], b"+OK\r\n");
    check(&mut store, &[b"SET", b"k", b"x", b"NX"], b"$-1\r\n");
    check(&mut store, &[b"SET", b"x", b"x", b"XX"], b"$-1\r\n");
    check(&mut store, &[b"DBSIZE"], b":2\r\n");
    check(&mut store, &[b"SET", b"x", b"1", b"NX"], b"+OK\r\n");
    check(&mut store, &[b"DBSIZE"], b":3\r\n");
    check(&mut store, &[b"SET", b"k", b"y", b"XX"], b"+OK\r\n");
    check(&mut store, &[b"APPEND", b"k", b"z"], b":2\r\n");
    check(&mut store, &[b"DBSIZE"], b":3\r\n");
    check(&mut store, &[b"INCR", b"\0"], b":1\r\n");
    check(&mut store, &[b"DBSIZE"], b":4\r\n");
    check(&mut store, &[b"DEL", b"k", b"k"], b":1\r\n");
    check(&mut store, &[b"DEL", b"k"], b":0\r\n");
    check(&mut store, &[b"DBSIZE"], b":3\r\n");
}

#[test]
fn counters_and_appends_share_the_same_decimal_bytes() {
    let mut store = Store::new();
    check(&mut store, &[b"SET", b"counter", b"10"], b"+OK\r\n");
    check(&mut store, &[b"APPEND", b"counter", b"5"], b":3\r\n");
    check(&mut store, &[b"GET", b"counter"], b"$3\r\n105\r\n");
    check(&mut store, &[b"INCR", b"counter"], b":106\r\n");
    check(&mut store, &[b"STRLEN", b"counter"], b":3\r\n");
    check(&mut store, &[b"DECRBY", b"counter", b"106"], b":0\r\n");
    check(&mut store, &[b"STRLEN", b"counter"], b":1\r\n");
    check(&mut store, &[b"DECR", b"counter"], b":-1\r\n");
    check(&mut store, &[b"STRLEN", b"counter"], b":2\r\n");
    check(&mut store, &[b"APPEND", b"counter", b"0"], b":3\r\n");
    check(&mut store, &[b"INCR", b"counter"], b":-9\r\n");
    check(&mut store, &[b"SET", b"counter", b"100"], b"+OK\r\n");
    check(&mut store, &[b"APPEND", b"counter", b"abc"], b":6\r\n");
    check(
        &mut store,
        &[b"INCR", b"counter"],
        b"-ERR value is not an integer or out of range\r\n",
    );
    check(&mut store, &[b"GET", b"counter"], b"$6\r\n100abc\r\n");
    assert_eq!(store.stats().failed_mutations, 1);
}

#[test]
fn append_moves_new_buffers_and_accounts_for_spare_space_and_growth() {
    let mut store = Store::new();
    let mut key = Vec::with_capacity(40);
    key.extend_from_slice(b"key");
    let mut suffix = Vec::with_capacity(32);
    suffix.extend_from_slice(b"ab");
    let (key_cap, value_cap, pointer) = (key.capacity(), suffix.capacity(), suffix.as_ptr());
    let frame = Frame::Array(vec![
        bulk(b"APPEND"),
        Frame::BulkString(key),
        Frame::BulkString(suffix),
    ]);
    assert_eq!(execute(frame, &mut store), Frame::Integer(2));
    let stats = store.stats();
    assert_eq!(stats.key_count, 1);
    assert_eq!(stats.key_bytes, 3);
    assert_eq!(stats.value_bytes, 2);
    assert_eq!(stats.key_capacity_bytes, key_cap);
    assert_eq!(stats.value_capacity_bytes, value_cap);
    assert_eq!(stats.peak_dataset_bytes, 5);
    assert_eq!(stats.successful_writes, 1);

    check(&mut store, &[b"APPEND", b"key", b"cd"], b":4\r\n");
    let Some(Value::String(bytes)) = store.get(b"key") else {
        panic!("missing value")
    };
    assert_eq!(bytes.as_ptr(), pointer);
    assert_eq!(bytes, b"abcd");
    assert_eq!(store.stats().value_capacity_bytes, value_cap);
    assert_eq!(store.stats().successful_writes, 2);

    let extra = vec![0xff; value_cap];
    assert_eq!(
        send(&mut store, &[b"APPEND", b"key", &extra]),
        Frame::Integer((value_cap + 4) as i64)
    );
    let stats = store.stats();
    let Some(Value::String(bytes)) = store.get(b"key") else {
        panic!("missing value")
    };
    assert_eq!(&bytes[..4], b"abcd");
    assert_eq!(&bytes[4..], extra);
    assert_eq!(stats.key_capacity_bytes, key_cap);
    assert_eq!(stats.value_capacity_bytes, bytes.capacity());
    assert!(stats.value_capacity_bytes > value_cap);
    assert_eq!(stats.value_bytes, value_cap + 4);
    assert_eq!(stats.peak_dataset_bytes, value_cap + 7);
    assert_eq!(stats.successful_writes, 3);
    assert_eq!(stats.failed_mutations, 0);
}

#[test]
fn arity_and_non_bulk_errors_preserve_contents_and_every_statistic() {
    let mut store = Store::new();
    check(&mut store, &[b"SET", b"k", b"old"], b"+OK\r\n");
    let before = store.stats();
    for (name, arity) in [("append", 2), ("strlen", 1), ("dbsize", 0)] {
        let args = [name.as_bytes(), b"k", b"value", b"extra"];
        let error = format!("-ERR wrong number of arguments for '{name}' command\r\n");
        for count in 0..=3 {
            if count != arity {
                check(&mut store, &args[..=count], error.as_bytes());
            }
        }
        for index in 1..=arity.max(1) {
            let mut items: Vec<_> = args[..=arity.max(1)].iter().map(|arg| bulk(arg)).collect();
            items[index] = Frame::NullBulkString;
            assert_error(
                execute(Frame::Array(items), &mut store),
                "ERR arguments must be bulk strings",
            );
        }
    }
    assert_eq!(store.stats(), before);
    check(&mut store, &[b"GET", b"k"], b"$3\r\nold\r\n");
}

fn append_with_limit(store: &mut Store, suffix: &[u8], limit: usize) -> Frame {
    strings::append(store, vec![bulk(b"k"), bulk(suffix)].into_iter(), limit)
}

#[test]
fn append_checks_the_combined_length_before_writing() {
    assert!(!strings::append_fits(usize::MAX, 1, usize::MAX));
    assert!(strings::append_fits(usize::MAX - 1, 1, usize::MAX));
    let mut store = Store::new();
    let before = store.stats();
    assert_error(append_with_limit(&mut store, b"12345", 4), TOO_LARGE);
    assert_eq!(store.stats(), before);
    assert_eq!(append_with_limit(&mut store, b"12", 4), Frame::Integer(2));
    assert_eq!(append_with_limit(&mut store, b"3", 4), Frame::Integer(3));
    let before = store.stats();
    assert_error(append_with_limit(&mut store, b"45", 4), TOO_LARGE);
    assert_eq!(store.stats(), before);
    check(&mut store, &[b"GET", b"k"], b"$3\r\n123\r\n");
    assert_eq!(append_with_limit(&mut store, b"4", 4), Frame::Integer(4));
    assert_eq!(append_with_limit(&mut store, b"", 4), Frame::Integer(4));
    let before = store.stats();
    assert_error(append_with_limit(&mut store, b"5", 4), TOO_LARGE);
    assert_eq!(store.stats(), before);
    assert_eq!(before.successful_writes, 4);
    check(&mut store, &[b"GET", b"k"], b"$4\r\n1234\r\n");
}

#[test]
fn direct_dispatch_rejects_oversized_values_before_any_write_or_condition() {
    assert_eq!(MAX_STRING_SIZE, 16 * 1024 * 1024);
    let mut store = Store::new();
    check(&mut store, &[b"SET", b"k", b"old"], b"+OK\r\n");
    let before = store.stats();
    // Build one oversized frame at a time, bypassing the RESP2 decoder.
    let large = || Frame::BulkString(vec![0; MAX_STRING_SIZE + 1]);
    for option in [None, Some(b"NX"), Some(b"XX")] {
        for key in [b"k".as_slice(), b"missing"] {
            let mut items = vec![bulk(b"SET"), bulk(key), large()];
            if let Some(option) = option {
                items.push(bulk(option));
            }
            assert_error(execute(Frame::Array(items), &mut store), TOO_LARGE);
            assert_eq!(store.stats(), before);
        }
    }
    let batch = Frame::Array(vec![
        bulk(b"MSET"),
        bulk(b"k"),
        bulk(b"new"),
        bulk(b"other"),
        bulk(b"partial"),
        bulk(b"bad"),
        large(),
        bulk(b"bad"),
        bulk(b"last"),
    ]);
    assert_error(execute(batch, &mut store), TOO_LARGE);
    let append = Frame::Array(vec![bulk(b"APPEND"), bulk(b"missing"), large()]);
    assert_error(execute(append, &mut store), TOO_LARGE);
    assert_eq!(store.stats(), before);
    check(&mut store, &[b"GET", b"k"], b"$3\r\nold\r\n");
    check(&mut store, &[b"DBSIZE"], b":1\r\n");
}

#[test]
fn exact_limit_is_inclusive_and_standalone_storage_can_go_further() {
    let mut store = Store::new();
    let value = Frame::BulkString(vec![0; MAX_STRING_SIZE]);
    assert_eq!(
        execute(
            Frame::Array(vec![bulk(b"MSET"), bulk(b"k"), value]),
            &mut store
        ),
        ok()
    );
    assert_eq!(
        send(&mut store, &[b"APPEND", b"k", b""]),
        Frame::Integer(MAX_STRING_SIZE as i64)
    );
    let before = store.stats();
    assert_error(send(&mut store, &[b"APPEND", b"k", b"x"]), TOO_LARGE);
    assert_eq!(store.stats(), before);
    assert_eq!(
        store.append(b"k".to_vec(), vec![1]),
        Ok(MAX_STRING_SIZE + 1)
    );
    assert_eq!(store.strlen(b"k"), MAX_STRING_SIZE + 1);
}

proptest::proptest! {
    #![proptest_config({
        use proptest::test_runner::{Config, RngSeed};
        let mut config = Config::default();
        if matches!(config.rng_seed, RngSeed::Random) {
            config.rng_seed = RngSeed::Fixed(314159);
        }
        config
    })]

    #[test]
    fn bounded_appends_match_concatenation_or_preserve_all_state(
        limit in 0usize..=64,
        suffixes in proptest::collection::vec(
            proptest::collection::vec(proptest::num::u8::ANY, 0..=32), 1..=16),
    ) {
        let mut store = Store::new();
        let mut model: Option<Vec<u8>> = None;
        for suffix in suffixes {
            let before = store.stats();
            let mut candidate = model.clone().unwrap_or_default();
            candidate.extend_from_slice(&suffix);
            let reply = append_with_limit(&mut store, &suffix, limit);
            if candidate.len() <= limit {
                proptest::prop_assert_eq!(reply, Frame::Integer(candidate.len() as i64));
                proptest::prop_assert_eq!(store.stats().successful_writes, before.successful_writes + 1);
                model = Some(candidate);
            } else {
                proptest::prop_assert_eq!(reply, Frame::Error(TOO_LARGE.into()));
                proptest::prop_assert_eq!(store.stats(), before);
            }
            let expected = model.as_deref().map_or(Frame::NullBulkString, bulk);
            proptest::prop_assert_eq!(send(&mut store, &[b"GET", b"k"]), expected);
            proptest::prop_assert_eq!(store.len(), usize::from(model.is_some()));
        }
    }
}
