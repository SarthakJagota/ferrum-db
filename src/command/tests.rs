use super::*;
use crate::protocol::{decode, encode};
use crate::storage::Value;

mod batches;
mod expiration;
mod info;
mod integers;
mod set_expiration;
mod strings_and_size;

fn bulk(bytes: &[u8]) -> Frame {
    Frame::BulkString(bytes.to_vec())
}

fn run(parts: &[&[u8]]) -> Frame {
    send(&mut Store::new(), parts)
}

fn send(store: &mut Store, parts: &[&[u8]]) -> Frame {
    execute(
        Frame::Array(parts.iter().map(|bytes| bulk(bytes)).collect()),
        store,
    )
}

fn assert_error(response: Frame, expected: &str) {
    assert_eq!(response, Frame::Error(expected.into()));
    let mut wire = Vec::new();
    encode(&response, &mut wire).unwrap();
    assert!(wire.len() <= 64);
    assert_eq!(decode(&wire), Ok(Some((response, wire.len()))));
}

#[test]
fn ping_without_message_returns_simple_pong() {
    for name in [b"PING", b"ping", b"pInG"] {
        assert_eq!(run(&[name]), Frame::SimpleString("PONG".into()));
    }
}

#[test]
fn ping_with_message_preserves_bulk_type_and_bytes() {
    for message in [b"hello".as_slice(), b"", b"\xff\0\r\n"] {
        assert_eq!(run(&[b"PING", message]), bulk(message));
    }
}

#[test]
fn ping_rejects_extra_arguments() {
    assert_error(
        run(&[b"ping", b"a", b"b"]),
        "ERR wrong number of arguments for 'ping' command",
    );
}

#[test]
fn echo_accepts_mixed_case_and_empty_messages() {
    assert_eq!(run(&[b"eChO", b"hello"]), bulk(b"hello"));
    assert_eq!(run(&[b"echo", b""]), bulk(b""));
}

#[test]
fn echo_preserves_every_byte_and_embedded_crlf() {
    let mut bytes: Vec<u8> = (0..=255).collect();
    bytes.extend_from_slice(b"\r\n\0\xff");
    assert_eq!(run(&[b"ECHO", &bytes]), bulk(&bytes));
}

#[test]
fn replies_reuse_the_owned_message_allocation() {
    for name in [b"PING", b"ECHO"] {
        let message = vec![42; 8192];
        let address = message.as_ptr();
        let request = Frame::Array(vec![bulk(name), Frame::BulkString(message)]);
        let Frame::BulkString(reply) = execute(request, &mut Store::new()) else {
            panic!("expected a bulk reply");
        };
        assert_eq!(reply.as_ptr(), address);
    }
}

#[test]
fn echo_requires_exactly_one_argument() {
    let error = "ERR wrong number of arguments for 'echo' command";
    assert_error(run(&[b"ECHO"]), error);
    assert_error(run(&[b"ECHO", b"a", b"b"]), error);
}

#[test]
fn unknown_or_binary_names_cannot_inject_or_expand_error_replies() {
    for name in [
        b"UNKNOWN".as_slice(),
        b"",
        b"PING\0",
        b"\xff\r\n+OK",
        &[b'x'; 8192],
    ] {
        assert_error(run(&[name]), "ERR unknown command");
    }
}

#[test]
fn rejects_non_array_requests() {
    for frame in [
        Frame::NullArray,
        Frame::NullBulkString,
        Frame::Integer(1),
        Frame::SimpleString("PING".into()),
        Frame::Error("oops".into()),
        bulk(b"PING"),
    ] {
        assert_error(
            execute(frame, &mut Store::new()),
            "ERR expected a command array",
        );
    }
}

#[test]
fn requires_a_bulk_command_name() {
    for items in [
        vec![],
        vec![Frame::NullBulkString],
        vec![Frame::SimpleString("PING".into())],
    ] {
        assert_error(
            execute(Frame::Array(items), &mut Store::new()),
            "ERR expected a bulk string command name",
        );
    }
}

#[test]
fn rejects_non_bulk_arguments() {
    for arg in [
        Frame::Integer(42),
        Frame::NullBulkString,
        Frame::NullArray,
        Frame::Array(vec![]),
        Frame::SimpleString("text".into()),
        Frame::Error("bad".into()),
    ] {
        let request = Frame::Array(vec![bulk(b"ECHO"), arg]);
        assert_error(
            execute(request, &mut Store::new()),
            "ERR arguments must be bulk strings",
        );
    }
}

fn ok() -> Frame {
    Frame::SimpleString("OK".into())
}

#[test]
fn set_moves_owned_bytes_and_get_returns_an_independent_copy() {
    let mut store = Store::new();
    let mut key = Vec::with_capacity(64);
    key.extend_from_slice(b"\xff\0\r\n");
    let mut bytes = Vec::with_capacity(256);
    bytes.extend_from_slice(b"\x80\r\n\0binary");
    let capacities = (key.capacity(), bytes.capacity());
    let ptr = bytes.as_ptr();
    let request = Frame::Array(vec![
        bulk(b"sEt"),
        Frame::BulkString(key),
        Frame::BulkString(bytes),
    ]);
    assert_eq!(execute(request, &mut store), ok());
    let stats = store.stats();
    assert_eq!(
        (stats.key_capacity_bytes, stats.value_capacity_bytes),
        capacities
    );
    let Some(Value::String(saved)) = store.get(b"\xff\0\r\n") else {
        panic!("missing binary key");
    };
    assert_eq!(saved.as_ptr(), ptr);
    let reply = send(&mut store, &[b"gEt", b"\xff\0\r\n"]);
    assert_eq!(reply, bulk(b"\x80\r\n\0binary"));
    assert_eq!(store.stats(), stats);
    assert_eq!(
        send(&mut store, &[b"DEL", b"\xff\0\r\n"]),
        Frame::Integer(1)
    );
    assert_eq!(reply, bulk(b"\x80\r\n\0binary"));
}

#[test]
fn overwrite_adjusts_logical_and_retained_bytes_and_preserves_neighbors() {
    let mut store = Store::new();
    assert_eq!(send(&mut store, &[b"SET", b"k", b"first"]), ok());
    let s = store.stats();
    assert_eq!(
        (s.key_count, s.dataset_bytes(), s.successful_writes),
        (1, 6, 1)
    );
    assert_eq!(send(&mut store, &[b"SET", b"K", b"other"]), ok());
    assert_eq!(send(&mut store, &[b"SET", b"k", b"v"]), ok());
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"v"));
    assert_eq!(send(&mut store, &[b"GET", b"K"]), bulk(b"other"));
    let s = store.stats();
    assert_eq!((s.key_count, s.key_bytes, s.value_bytes), (2, 2, 6));
    assert_eq!((s.dataset_bytes(), s.peak_dataset_bytes), (8, 12));
    assert_eq!(s.successful_writes, 3);
    let capacity: usize = [b"k", b"K"]
        .iter()
        .map(|key| {
            let Value::String(bytes) = store.get(*key).unwrap();
            bytes.capacity()
        })
        .sum();
    assert_eq!(s.value_capacity_bytes, capacity);
}

#[test]
fn empty_keys_and_values_are_distinct_from_missing_keys() {
    let mut store = Store::new();
    assert_eq!(send(&mut store, &[b"GET", b""]), Frame::NullBulkString);
    assert_eq!(send(&mut store, &[b"SET", b"", b""]), ok());
    assert_eq!(send(&mut store, &[b"GET", b""]), bulk(b""));
    assert_eq!(
        send(&mut store, &[b"EXISTS", b"", b"", b"x"]),
        Frame::Integer(2)
    );
    assert_eq!(send(&mut store, &[b"DEL", b""]), Frame::Integer(1));
    assert_eq!(send(&mut store, &[b"GET", b""]), Frame::NullBulkString);
}

#[test]
fn repeated_reads_and_connection_commands_leave_statistics_unchanged() {
    let mut store = Store::new();
    assert_eq!(send(&mut store, &[b"SET", b"key", b"value"]), ok());
    let before = store.stats();
    for _ in 0..3 {
        assert_eq!(send(&mut store, &[b"GET", b"key"]), bulk(b"value"));
        assert_eq!(send(&mut store, &[b"GET", b"Key"]), Frame::NullBulkString);
        assert_eq!(
            send(&mut store, &[b"eXiStS", b"key", b"Key", b"key"]),
            Frame::Integer(2)
        );
        assert_eq!(send(&mut store, &[b"EXISTS", b"Key"]), Frame::Integer(0));
        assert_eq!(
            send(&mut store, &[b"PING"]),
            Frame::SimpleString("PONG".into())
        );
        for cmd in [b"Ping", b"Echo"] {
            for message in [b"".as_slice(), b"\0\xff\r\n"] {
                assert_eq!(send(&mut store, &[cmd, message]), bulk(message));
            }
        }
        assert_eq!(store.stats(), before);
    }
    assert_eq!(store.get(b"key"), Some(&Value::String(b"value".to_vec())));
}

#[test]
fn exists_counts_occurrences_and_del_counts_only_actual_removals() {
    let mut store = Store::new();
    for key in [b"a", b"b", b"c"] {
        assert_eq!(send(&mut store, &[b"SET", key, b"v"]), ok());
    }
    let before = store.stats();
    assert_eq!(
        send(&mut store, &[b"EXISTS", b"a", b"a", b"b", b"absent"]),
        Frame::Integer(3)
    );
    assert_eq!(store.stats(), before);
    assert_eq!(
        send(&mut store, &[b"dEl", b"a", b"a", b"absent", b"b"]),
        Frame::Integer(2)
    );
    let after = store.stats();
    assert_eq!(after.successful_deletions, 2);
    assert_eq!(after.successful_writes, 3);
    assert_eq!(
        (
            after.key_count,
            after.dataset_bytes(),
            after.peak_dataset_bytes
        ),
        (1, 2, 6)
    );
    assert_eq!(send(&mut store, &[b"DEL", b"a"]), Frame::Integer(0));
    assert_eq!(send(&mut store, &[b"GET", b"b"]), Frame::NullBulkString);
    assert_eq!(send(&mut store, &[b"GET", b"c"]), bulk(b"v"));
    assert_eq!(store.stats(), after);
}

#[test]
fn invalid_arities_and_set_options_preserve_the_previous_value() {
    let mut store = Store::new();
    assert_eq!(send(&mut store, &[b"SET", b"k", b"old"]), ok());
    let before = store.stats();
    for parts in [&[b"SET".as_slice()][..], &[b"SET", b"k"]] {
        assert_error(
            send(&mut store, parts),
            "ERR wrong number of arguments for 'set' command",
        );
    }
    for parts in [
        &[b"SET".as_slice(), b"k", b"new", b"extra"][..],
        &[b"SET", b"k", b"new", b"NX", b"XX"],
        &[b"SET", b"k", b"new", b"XX", b"NX"],
        &[b"SET", b"k", b"new", b"NX", b"NX"],
        &[b"SET", b"k", b"new", b"XX", b"XX"],
        &[b"SET", b"k", b"new", b"EX"],
        &[b"SET", b"k", b"new", b"PX", b"1000", b"EX", b"10"],
        &[b"SET", b"k", b"new", b"GET"],
        &[b"SET", b"k", b"new", b"KEEPTTL", b"KEEPTTL"],
        &[b"SET", b"missing", b"v", b"UNKNOWN"],
        &[b"SET", b"k", b"new", b"\xff\r\n"],
    ] {
        assert_error(send(&mut store, parts), "ERR syntax error");
        assert_eq!(store.stats(), before);
        assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"old"));
    }
    for (cmd, name) in [
        (b"GET".as_slice(), "get"),
        (b"DEL", "del"),
        (b"EXISTS", "exists"),
    ] {
        assert_error(
            send(&mut store, &[cmd]),
            &format!("ERR wrong number of arguments for '{name}' command"),
        );
    }
    assert_error(
        send(&mut store, &[b"GET", b"k", b"k"]),
        "ERR wrong number of arguments for 'get' command",
    );
    assert_eq!(store.stats(), before);
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"old"));
    assert_eq!(send(&mut store, &[b"SET", b"k", b"new"]), ok());
    assert_eq!(send(&mut store, &[b"GET", b"k"]), bulk(b"new"));
}

#[test]
fn non_bulk_arguments_are_rejected_before_any_mutation() {
    let mut store = Store::new();
    for key in [b"a", b"b"] {
        assert_eq!(send(&mut store, &[b"SET", key, b"old"]), ok());
    }
    let before = store.stats();
    for request in [
        vec![bulk(b"DEL"), bulk(b"a"), bulk(b"b"), Frame::Integer(1)],
        vec![bulk(b"DEL"), bulk(b"a"), Frame::NullBulkString, bulk(b"b")],
        vec![bulk(b"EXISTS"), bulk(b"a"), Frame::NullArray],
        vec![bulk(b"SET"), bulk(b"a"), Frame::Integer(1)],
        vec![bulk(b"SET"), bulk(b"a"), bulk(b"v"), Frame::NullBulkString],
        vec![bulk(b"SET"), Frame::NullBulkString, bulk(b"new")],
        vec![bulk(b"GET"), Frame::Array(vec![])],
    ] {
        assert_error(
            execute(Frame::Array(request), &mut store),
            "ERR arguments must be bulk strings",
        );
        assert_eq!(store.stats(), before);
        for key in [b"a", b"b"] {
            assert_eq!(send(&mut store, &[b"GET", key]), bulk(b"old"));
        }
    }
}
