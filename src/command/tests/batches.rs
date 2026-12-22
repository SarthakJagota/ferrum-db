use super::*;
use crate::protocol::bulk_array_size;

const LIMIT_ERROR: &str = "ERR response exceeds configured limit";

#[test]
fn mset_moves_one_pair_and_preserves_other_keys_on_replacement() {
    let mut store = Store::new();
    let mut key = Vec::with_capacity(32);
    key.extend_from_slice(b"a");
    let mut bytes = Vec::with_capacity(128);
    bytes.extend_from_slice(b"one");
    let address = bytes.as_ptr();
    let capacity = key.capacity() + bytes.capacity();
    let frame = Frame::Array(vec![
        bulk(b"mSeT"),
        Frame::BulkString(key),
        Frame::BulkString(bytes),
    ]);
    assert_eq!(execute(frame, &mut store), ok());
    let Value::String(saved) = store.get(b"a").unwrap();
    assert_eq!(saved.as_ptr(), address);
    assert_eq!(store.stats().buffer_capacity_bytes(), capacity);
    assert_eq!(send(&mut store, &[b"SET", b"other", b"keep"]), ok());
    assert_eq!(
        send(&mut store, &[b"MSET", b"a", b"new", b"A", b"two"]),
        ok()
    );
    assert_eq!(send(&mut store, &[b"GET", b"a"]), bulk(b"new"));
    assert_eq!(send(&mut store, &[b"GET", b"A"]), bulk(b"two"));
    assert_eq!(send(&mut store, &[b"GET", b"other"]), bulk(b"keep"));
}

#[test]
fn duplicate_pairs_count_as_writes_but_peak_uses_only_the_completed_batch() {
    let mut store = Store::new();
    assert_eq!(
        send(
            &mut store,
            &[b"MSET", b"a", &[7; 4096], b"b", b"22", b"a", b"1"]
        ),
        ok()
    );
    assert_eq!(send(&mut store, &[b"GET", b"a"]), bulk(b"1"));
    let stats = store.stats();
    assert_eq!((stats.successful_writes, stats.key_count), (3, 2));
    assert_eq!((stats.key_bytes, stats.value_bytes), (2, 3));
    assert_eq!((stats.dataset_bytes(), stats.peak_dataset_bytes), (5, 5));
    assert_eq!(stats.buffer_capacity_bytes(), 5);
}

#[test]
fn invalid_mset_shape_or_types_never_publish_a_prefix() {
    let mut store = Store::new();
    assert_eq!(send(&mut store, &[b"SET", b"a", b"old"]), ok());
    let before = store.stats();
    for parts in [
        &[b"MSET".as_slice()][..],
        &[b"MSET", b"a"],
        &[b"MSET", b"a", b"1", b"b"],
        &[b"MSET", b"a", b"1", b"b", b"2", b"c"],
    ] {
        assert_error(
            send(&mut store, parts),
            "ERR wrong number of arguments for 'mset' command",
        );
        assert_eq!(store.stats(), before);
    }
    for args in [
        vec![bulk(b"a"), bulk(b"1"), bulk(b"b"), Frame::Integer(2)],
        vec![bulk(b"a"), bulk(b"1"), Frame::NullBulkString, bulk(b"2")],
        vec![bulk(b"a"), Frame::Array(vec![]), bulk(b"b"), bulk(b"2")],
    ] {
        let mut items = vec![bulk(b"MSET")];
        items.extend(args);
        assert_error(
            execute(Frame::Array(items), &mut store),
            "ERR arguments must be bulk strings",
        );
        assert_eq!(store.stats(), before);
        assert_eq!(send(&mut store, &[b"GET", b"a"]), bulk(b"old"));
        assert!(!store.contains_key(b"b"));
    }
}

#[test]
fn mget_preserves_binary_data_empty_values_missing_keys_and_positions() {
    let mut store = Store::new();
    let unicode = "水🦀".as_bytes();
    let binary = b"\xff\r\n\0";
    assert_eq!(
        send(
            &mut store,
            &[b"MSET", b"", b"", binary, unicode, unicode, binary]
        ),
        ok()
    );
    let before = store.stats();
    assert_eq!(
        send(&mut store, &[b"MGET", binary]),
        Frame::Array(vec![bulk(unicode)])
    );
    assert_eq!(
        send(&mut store, &[b"MGET", b"x", b"y"]),
        Frame::Array(vec![Frame::NullBulkString, Frame::NullBulkString])
    );
    assert_eq!(
        send(&mut store, &[b"mGeT", binary, b"x", b"", unicode, binary]),
        Frame::Array(vec![
            bulk(unicode),
            Frame::NullBulkString,
            bulk(b""),
            bulk(binary),
            bulk(unicode)
        ])
    );
    assert_error(
        send(&mut store, &[b"MGET"]),
        "ERR wrong number of arguments for 'mget' command",
    );
    assert_error(
        execute(
            Frame::Array(vec![bulk(b"MGET"), bulk(binary), Frame::NullBulkString]),
            &mut store,
        ),
        "ERR arguments must be bulk strings",
    );
    assert_eq!(store.stats(), before);
}

#[test]
fn mget_exact_wire_includes_missing_and_duplicate_results() {
    let mut store = Store::new();
    assert_eq!(
        send(&mut store, &[b"MSET", b"a", b"hello", b"b", b"world"]),
        ok()
    );
    let reply = send(&mut store, &[b"MGET", b"a", b"missing", b"b", b"a"]);
    let mut wire = Vec::new();
    encode(&reply, &mut wire).unwrap();
    assert_eq!(
        wire,
        b"*4\r\n$5\r\nhello\r\n$-1\r\n$5\r\nworld\r\n$5\r\nhello\r\n"
    );
}

#[test]
fn conditional_writes_distinguish_absence_from_an_empty_value() {
    let mut store = Store::new();
    let key = b"\0\xff\r\n";
    assert_eq!(send(&mut store, &[b"SeT", key, b"", b"nX"]), ok());
    let first = store.stats();
    assert_eq!(
        (first.successful_writes, first.dataset_bytes()),
        (1, key.len())
    );
    assert_eq!(
        send(&mut store, &[b"SET", key, b"ignored", b"NX"]),
        Frame::NullBulkString
    );
    assert_eq!(send(&mut store, &[b"GET", key]), bulk(b""));
    assert_eq!(
        send(&mut store, &[b"set", b"", b"ignored", b"xx"]),
        Frame::NullBulkString
    );
    assert!(!store.contains_key(b""));
    let mut rejected = first;
    rejected.rejected_conditional_writes = 2;
    assert_eq!(store.stats(), rejected);
    let binary = b"\x80\0\r\n";
    assert_eq!(send(&mut store, &[b"SET", key, binary, b"Xx"]), ok());
    assert_eq!(send(&mut store, &[b"GET", key]), bulk(binary));
    let replaced = store.stats();
    assert_eq!(
        (
            replaced.successful_writes,
            replaced.rejected_conditional_writes
        ),
        (2, 2)
    );
    assert_eq!(replaced.value_capacity_bytes, binary.len());
    assert_eq!(replaced.dataset_bytes(), key.len() + binary.len());
    assert_eq!(send(&mut store, &[b"SET", b"", b"", b"nx"]), ok());
    assert_eq!(send(&mut store, &[b"SET", b"", b"", b"XX"]), ok());
}

#[test]
fn option_names_are_ordinary_bytes_in_key_or_value_positions() {
    let mut store = Store::new();
    for value in [b"NX", b"XX"] {
        assert_eq!(send(&mut store, &[b"SET", b"NX", value]), ok());
        assert_eq!(send(&mut store, &[b"GET", b"NX"]), bulk(value));
    }
    assert_eq!(store.stats().rejected_conditional_writes, 0);
}

#[test]
fn mget_accepts_exact_and_under_budget_and_rejects_one_byte_over() {
    // *4 CRLF, two one-byte bulks, null and empty = 4 + 14 + 5 + 6.
    let mut store = Store::new();
    assert_eq!(send(&mut store, &[b"MSET", b"k", b"a", b"e", b""]), ok());
    let before = store.stats();
    let keys: &[&[u8]] = &[b"k", b"x", b"e", b"k"];
    assert_error(strings::mget(&mut store, keys, 28), LIMIT_ERROR);
    for limit in [29, 30] {
        let reply = strings::mget(&mut store, keys, limit);
        let mut wire = Vec::new();
        encode(&reply, &mut wire).unwrap();
        assert_eq!(wire, b"*4\r\n$1\r\na\r\n$-1\r\n$0\r\n\r\n$1\r\na\r\n");
        assert_eq!(wire.len(), 29);
    }
    assert_eq!(store.stats(), before);
}

#[test]
fn predicted_lengths_match_encoder_across_decimal_boundaries() {
    for count in [0, 1, 9, 10, 99, 100] {
        for length in [None, Some(0), Some(9), Some(10), Some(99), Some(100)] {
            let items = (0..count)
                .map(|_| length.map_or(Frame::NullBulkString, |n| Frame::BulkString(vec![0; n])))
                .collect();
            let mut wire = Vec::new();
            encode(&Frame::Array(items), &mut wire).unwrap();
            let lengths = || (0..count).map(|_| length);
            assert_eq!(bulk_array_size(lengths(), wire.len()), Some(wire.len()));
            assert_eq!(bulk_array_size(lengths(), wire.len() - 1), None);
        }
    }
}

#[test]
fn response_sizing_rejects_overflow_and_stops_at_first_excess() {
    for huge in [usize::MAX, usize::MAX - 26] {
        assert_eq!(
            bulk_array_size([Some(huge), Some(100)].into_iter(), usize::MAX),
            None
        );
    }
    let mut visited = 0;
    let lengths = [Some(10), Some(1), None]
        .into_iter()
        .inspect(|_| visited += 1);
    assert_eq!(bulk_array_size(lengths, 20), None);
    assert_eq!(visited, 1);
}

#[test]
fn repeated_references_exceed_the_budget_on_framing_alone_and_allow_recovery() {
    let mut store = Store::new();
    let bytes = vec![7; 64 * 1024];
    assert_eq!(send(&mut store, &[b"SET", b"k", &bytes]), ok());
    let before = store.stats();
    // 512 references, just one 64 KiB stored allocation. The raw data alone
    // fills 32 MiB, so the borrowed size check must reject the framed array.
    let mut args = vec![b"MGET".as_slice()];
    args.extend(std::iter::repeat_n(b"k".as_slice(), 512));
    assert_error(send(&mut store, &args), LIMIT_ERROR);
    assert_eq!(
        send(&mut store, &[b"MGET", b"k"]),
        Frame::Array(vec![bulk(&bytes)])
    );
    assert_eq!(store.stats(), before);
}

fn size_config() -> proptest::test_runner::Config {
    use proptest::test_runner::{Config, RngSeed};
    let mut config = Config::default();
    if matches!(config.rng_seed, RngSeed::Random) {
        config.rng_seed = RngSeed::Fixed(314159);
    }
    config
}

proptest::proptest! {
    #![proptest_config(size_config())]

    #[test]
    fn predicted_bulk_array_size_matches_encoding(
        lengths in proptest::collection::vec(proptest::option::of(0usize..=256), 0..=128),
    ) {
        let frames = lengths.iter().map(|&length| {
            length.map_or(Frame::NullBulkString, |n| Frame::BulkString(vec![0xff; n]))
        }).collect();
        let mut wire = Vec::new();
        encode(&Frame::Array(frames), &mut wire)?;
        let size = wire.len();
        proptest::prop_assert_eq!(bulk_array_size(lengths.iter().copied(), size), Some(size));
        proptest::prop_assert_eq!(bulk_array_size(lengths.iter().copied(), size - 1), None);
    }
}
