use super::*;

fn body(store: &mut Store, args: &[&[u8]]) -> String {
    let before = store.stats();
    let reply = send(store, args);
    assert_eq!(store.stats(), before);
    let mut wire = Vec::new();
    encode(&reply, &mut wire).unwrap();
    let Frame::BulkString(bytes) = reply else {
        panic!("expected INFO bulk string")
    };
    let text = String::from_utf8(bytes).unwrap();
    let size = text.len();
    assert_eq!(wire, format!("${size}\r\n{text}\r\n").as_bytes());
    assert!(!text.replace("\r\n", "").contains(['\r', '\n']));
    text
}

#[test]
fn default_all_and_everything_use_the_same_order_and_separators() {
    let mut store = Store::new();
    let sections = [
        b"server".as_slice(),
        b"memory",
        b"stats",
        b"keyspace",
        b"persistence",
    ];
    let parts: Vec<_> = sections
        .iter()
        .map(|name| body(&mut store, &[b"INFO", name]))
        .collect();
    for (part, title) in parts
        .iter()
        .zip(["Server", "Memory", "Stats", "Keyspace", "Persistence"])
    {
        assert!(part.starts_with(&format!("# {title}\r\n")));
        assert!(part.ends_with("\r\n"));
        assert!(!part.contains("\r\n\r\n"));
    }
    let expected = parts.join("\r\n");
    assert_eq!(body(&mut store, &[b"inFo"]), expected);
    for alias in [b"ALL".as_slice(), b"DeFaUlT", b"eVERYthing"] {
        assert_eq!(body(&mut store, &[b"INFO", alias]), expected);
        assert_eq!(
            body(&mut store, &[b"INFO", b"stats", alias, b"stats"]),
            expected
        );
    }
}

#[test]
fn fixed_selection_ignores_binary_names_and_deduplicates() {
    let mut store = Store::new();
    let names = [
        b"iNfO".as_slice(),
        b"KeYsPaCe",
        b"\xff\r\n",
        b"sERver",
        b"SERVER",
        b"",
    ];
    let expected = format!(
        "{}\r\n# Keyspace\r\n",
        body(&mut store, &[b"INFO", b"SERVER"])
    );
    assert_eq!(body(&mut store, &names), expected);
    let mut args = vec![b"INFO".as_slice()];
    args.extend(std::iter::repeat_n(b"memory".as_slice(), 4096));
    assert_eq!(
        body(&mut store, &args),
        body(&mut store, &[b"INFO", b"memory"])
    );
    let reply = send(
        &mut store,
        &[b"INFO", b"missing", b"server\0", b"\xff", b""],
    );
    let mut wire = Vec::new();
    encode(&reply, &mut wire).unwrap();
    assert_eq!(wire, b"$0\r\n\r\n");
}

#[test]
fn non_bulk_sections_are_rejected_even_after_all() {
    let mut store = Store::new();
    let before = store.stats();
    for invalid in [
        Frame::Integer(1),
        Frame::NullBulkString,
        Frame::Array(vec![]),
        Frame::SimpleString("server".into()),
    ] {
        let request = Frame::Array(vec![bulk(b"INFO"), bulk(b"all"), invalid]);
        assert_error(
            execute(request, &mut store),
            "ERR arguments must be bulk strings",
        );
    }
    assert_eq!(store.stats(), before);
}

#[test]
fn direct_dispatch_omits_unavailable_runtime_values() {
    let mut store = Store::new();
    let server = body(&mut store, &[b"INFO", b"server"]);
    assert_eq!(
        server,
        format!(
            "# Server\r\nferrumdb_version:{}\r\narch_bits:{}\r\nos:{}\r\n",
            env!("CARGO_PKG_VERSION"),
            usize::BITS,
            std::env::consts::OS
        )
    );
    assert!(!body(&mut store, &[b"INFO", b"stats"]).contains("total_commands_processed"));
}

#[test]
fn memory_reuses_exact_storage_totals_and_preserves_binary_values() {
    let mut store = Store::new();
    let key = b"\0\xff\r\n";
    let mut value = Vec::with_capacity(4096);
    value.resize(1536, 0xff);
    store.set(key.to_vec(), Value::String(value));
    let snapshot = store.stats();
    let memory = body(&mut store, &[b"INFO", b"MEMORY"]);
    for (name, expected) in [
        ("key", 4),
        ("value", 1536),
        ("dataset", 1540),
        ("key_capacity", snapshot.key_capacity_bytes),
        ("value_capacity", snapshot.value_capacity_bytes),
        ("buffer_capacity", snapshot.buffer_capacity_bytes()),
        ("peak_dataset", 1540),
        ("max_string", MAX_STRING_SIZE),
    ] {
        assert!(
            memory
                .lines()
                .any(|line| line == format!("ferrumdb_{name}_bytes:{expected}"))
        );
    }
    assert!(memory.contains("ferrumdb_value_human:1.50 KiB\r\n"));
    assert!(memory.contains("ferrumdb_max_string_human:16.00 MiB\r\n"));
    assert_eq!(store.get(key), Some(&Value::String(vec![0xff; 1536])));
    assert_eq!(
        send(&mut store, &[b"APPEND", key, b"\0"]),
        Frame::Integer(1537)
    );
    assert_eq!(send(&mut store, &[b"DEL", key]), Frame::Integer(1));
    let cleared = body(&mut store, &[b"INFO", b"memory"]);
    assert!(cleared.contains("ferrumdb_dataset_bytes:0\r\n"));
    assert!(cleared.contains("ferrumdb_buffer_capacity_bytes:0\r\n"));
    assert!(cleared.contains("ferrumdb_peak_dataset_bytes:1541\r\n"));
}

#[test]
fn keyspace_counts_distinct_keys_and_omits_an_empty_db0() {
    let mut store = Store::new();
    let mut check = |parts: &[&[u8]], count: usize| {
        send(&mut store, parts);
        let mut expected = String::from("# Keyspace\r\n");
        if count > 0 {
            expected.push_str(&format!("db0:keys={count},expires=0,avg_ttl=0\r\n"));
        }
        assert_eq!(body(&mut store, &[b"INFO", b"KEYSPACE"]), expected);
    };
    check(&[b"DBSIZE"], 0);
    check(&[b"SET", b"a", b"1"], 1);
    check(&[b"MSET", b"b", b"1", b"a", b"2", b"b", b"3"], 2);
    check(&[b"APPEND", b"", b""], 3);
    check(&[b"INCR", b"\xff"], 4);
    check(&[b"SET", b"missing", b"x", b"XX"], 4);
    check(&[b"DEL", b"a", b"b", b"", b"\xff"], 0);
}

#[test]
fn stats_separate_applied_key_mutations_storage_errors_and_rejections() {
    let mut store = Store::new();
    send(&mut store, &[b"MSET", b"a", b"0", b"b", b"1", b"a", b"x"]);
    send(&mut store, &[b"INCR", b"a"]);
    send(&mut store, &[b"INCRBY", b"b", b"bad"]);
    send(&mut store, &[b"SET", b"b", b"1", b"NX"]);
    send(&mut store, &[b"DEL", b"b", b"b"]);
    store.set_memory_limit(2);
    assert!(matches!(
        send(&mut store, &[b"SET", b"a", b"larger"]),
        Frame::Error(message) if message.starts_with("OOM ")
    ));
    assert_eq!(
        body(&mut store, &[b"INFO", b"STATS"]),
        "# Stats\r\nferrumdb_memory_rejections:1\r\nferrumdb_memory_pressure_expirations:0\r\n\
        ferrumdb_successful_mutations:4\r\nferrumdb_successful_writes:3\r\n\
        ferrumdb_successful_deletions:1\r\nferrumdb_failed_mutations:1\r\n\
        ferrumdb_rejected_conditional_writes:1\r\nexpired_keys:0\r\n\
        ferrumdb_active_expirations:0\r\nferrumdb_expiration_cycles:0\r\n\
        ferrumdb_expiration_clock_errors:0\r\nferrumdb_expiration_index_entries:0\r\n\
        ferrumdb_expiration_index_key_capacity_bytes:0\r\n\
        ferrumdb_lazy_expirations:0\r\nferrumdb_volatile_keys:0\r\nferrumdb_persistent_keys:1\r\n\
        evicted_keys:0\r\nferrumdb_eviction_index_entries:0\r\n\
        ferrumdb_eviction_index_key_capacity_bytes:0\r\n"
    );
}
