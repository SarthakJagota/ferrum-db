//! String command handlers receive bulk-only arguments from the dispatcher.

use std::vec::IntoIter;

use super::{MAX_STRING_SIZE, expiration::time_error, storage_error, wrong_arity};
use crate::protocol::{Frame, bulk_array_size};
use crate::storage::expiration::{SetCondition, SetError, SetExpiry, TimeError};
use crate::storage::{StorageError, Store, Value, parse_integer};

pub(super) fn set(store: &mut Store, mut args: IntoIter<Frame>) -> Frame {
    let (Some(Frame::BulkString(key)), Some(Frame::BulkString(bytes))) = (args.next(), args.next())
    else {
        return wrong_arity("set");
    };

    if bytes.len() > MAX_STRING_SIZE {
        return string_limit_error();
    }

    let value = Value::String(bytes);
    if args.len() == 0 {
        return store
            .try_set(key, value)
            .map_or_else(storage_error, |()| Frame::SimpleString("OK".into()));
    }
    let (condition, expiry) = match set_options(args) {
        Ok(options) => options,
        Err(error) => return error,
    };
    match store.set_with_options(key, value, condition, expiry) {
        Ok(true) => Frame::SimpleString("OK".into()),
        Ok(false) => Frame::NullBulkString,
        Err(SetError::Time(error)) => time_error("set", error),
        Err(SetError::Memory(error)) => storage_error(error),
    }
}

fn set_options(mut args: IntoIter<Frame>) -> Result<(SetCondition, SetExpiry), Frame> {
    let syntax_error = || Frame::Error("ERR syntax error".into());
    let mut condition = SetCondition::Always;
    let mut keep = false;
    let mut lifetime = None;
    while let Some(option) = args.next() {
        let Frame::BulkString(option) = option else {
            return Err(syntax_error());
        };
        let nx = option.eq_ignore_ascii_case(b"NX");
        if nx || option.eq_ignore_ascii_case(b"XX") {
            if !matches!(condition, SetCondition::Always) {
                return Err(syntax_error());
            }
            condition = if nx {
                SetCondition::IfMissing
            } else {
                SetCondition::IfPresent
            };
            continue;
        }
        if keep || lifetime.is_some() {
            return Err(syntax_error());
        }
        if option.eq_ignore_ascii_case(b"KEEPTTL") {
            keep = true;
            continue;
        }

        let seconds = option.eq_ignore_ascii_case(b"EX") || option.eq_ignore_ascii_case(b"EXAT");
        let absolute = option.eq_ignore_ascii_case(b"EXAT") || option.eq_ignore_ascii_case(b"PXAT");
        if !seconds && !absolute && !option.eq_ignore_ascii_case(b"PX") {
            return Err(syntax_error());
        }
        let Some(Frame::BulkString(argument)) = args.next() else {
            return Err(syntax_error());
        };
        lifetime = Some((argument, seconds, absolute));
    }
    // Redis reports a syntax error anywhere in the options before it looks at
    // the lifetime's value.
    let Some((argument, seconds, absolute)) = lifetime else {
        let expiry = if keep {
            SetExpiry::Keep
        } else {
            SetExpiry::Clear
        };
        return Ok((condition, expiry));
    };
    let milliseconds = parse_integer(&argument)
        .map_err(storage_error)?
        .checked_mul(if seconds { 1000 } else { 1 })
        .filter(|&ms| ms > 0)
        .ok_or_else(|| time_error("set", TimeError::DeadlineOutOfRange))?;
    let expiry = if absolute {
        SetExpiry::At(milliseconds)
    } else {
        SetExpiry::After(milliseconds)
    };
    Ok((condition, expiry))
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
    store
        .try_mset(pairs)
        .map_or_else(storage_error, |()| Frame::SimpleString("OK".into()))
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

    match store.append_if(key, suffix, |current, added| {
        append_fits(current, added, limit)
    }) {
        Ok(Some(len)) => length_reply(len),
        Ok(None) => string_limit_error(),
        Err(error) => storage_error(error),
    }
}

pub(super) fn strlen(store: &mut Store, args: &[Frame]) -> Frame {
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

pub(super) fn get(store: &mut Store, args: &[Frame]) -> Frame {
    let [Frame::BulkString(key)] = args else {
        return wrong_arity("get");
    };
    bulk_reply(store.get(key))
}

pub(super) fn mget(store: &mut Store, keys: &[&[u8]], limit: usize) -> Frame {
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
