//! String command handlers receive bulk-only arguments from the dispatcher.

use std::vec::IntoIter;

use super::{MAX_STRING_SIZE, storage_error, wrong_arity};
use crate::protocol::{Frame, bulk_array_size};
use crate::storage::{StorageError, Store, Value};

pub(super) fn set(store: &mut Store, mut args: IntoIter<Frame>) -> Frame {
    let (Some(Frame::BulkString(key)), Some(Frame::BulkString(bytes))) = (args.next(), args.next())
    else {
        return wrong_arity("set");
    };

    if bytes.len() > MAX_STRING_SIZE {
        return string_limit_error();
    }

    // Only the suffix after key and value can contain a condition.
    let value = Value::String(bytes);
    let written = match args.as_slice() {
        [] => {
            store.set(key, value);
            true
        }
        [Frame::BulkString(option)] if option.eq_ignore_ascii_case(b"NX") => {
            store.set_if_absent(key, value)
        }
        [Frame::BulkString(option)] if option.eq_ignore_ascii_case(b"XX") => {
            store.set_if_present(key, value)
        }
        _ => return Frame::Error("ERR syntax error".into()),
    };
    if written {
        Frame::SimpleString("OK".into())
    } else {
        Frame::NullBulkString
    }
}

pub(super) fn mset(store: &mut Store, mut args: IntoIter<Frame>) -> Frame {
    if args.len() == 0 {
        return wrong_arity("mset");
    }
    // Prepare complete owned pairs before the one mutating call. An unmatched
    // final key drops the temporary pairs without touching the database.
    let mut pairs = Vec::with_capacity(args.len() / 2);
    while let Some(key) = args.next() {
        let (Frame::BulkString(key), Some(Frame::BulkString(value))) = (key, args.next()) else {
            return wrong_arity("mset");
        };
        if value.len() > MAX_STRING_SIZE {
            return string_limit_error();
        }
        pairs.push((key, Value::String(value)));
    }
    store.mset(pairs);
    Frame::SimpleString("OK".into())
}

fn string_limit_error() -> Frame {
    Frame::Error("ERR string exceeds configured limit".into())
}

fn length_reply(len: usize) -> Frame {
    match i64::try_from(len) {
        Ok(n) => Frame::Integer(n),
        Err(_) => storage_error(StorageError::LengthOverflow),
    }
}

pub(super) fn append_fits(current: usize, added: usize, limit: usize) -> bool {
    current.checked_add(added).is_some_and(|len| len <= limit)
}

pub(super) fn append(store: &mut Store, mut args: IntoIter<Frame>, limit: usize) -> Frame {
    let (Some(Frame::BulkString(key)), Some(Frame::BulkString(suffix)), None) =
        (args.next(), args.next(), args.next())
    else {
        return wrong_arity("append");
    };

    // Keep the exclusive borrow across both lookups. A rejected write never
    // opens a map entry, grows a buffer or touches mutation counters.
    if !append_fits(store.strlen(&key), suffix.len(), limit) {
        return string_limit_error();
    }
    store
        .append(key, suffix)
        .map_or_else(storage_error, length_reply)
}

pub(super) fn strlen(store: &Store, args: &[Frame]) -> Frame {
    let [Frame::BulkString(key)] = args else {
        return wrong_arity("strlen");
    };
    length_reply(store.strlen(key))
}

fn bulk_reply(value: Option<&Value>) -> Frame {
    match value {
        Some(Value::String(bytes)) => Frame::BulkString(bytes.clone()),
        None => Frame::NullBulkString,
    }
}

pub(super) fn get(store: &Store, args: &[Frame]) -> Frame {
    let [Frame::BulkString(key)] = args else {
        return wrong_arity("get");
    };
    bulk_reply(store.get(key))
}

pub(super) fn mget(store: &Store, keys: &[&[u8]], limit: usize) -> Frame {
    let values = store.mget(keys);
    let lengths = values
        .iter()
        .map(|v| v.map(|Value::String(bytes)| bytes.len()));
    if bulk_array_size(lengths, limit).is_none() {
        return Frame::Error("ERR response exceeds configured limit".into());
    }
    // Each occurrence needs its own owned frame. Clone only after the
    // entire array fits, including framing and repeated positions.
    Frame::Array(values.into_iter().map(bulk_reply).collect())
}
