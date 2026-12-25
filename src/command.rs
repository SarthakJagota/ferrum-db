//! Execute complete RESP2 requests without depending on a socket.

use crate::protocol::Frame;
use crate::runtime::Runtime;
use crate::storage::{StorageError, Store};

mod expiration;
mod info;
mod integers;
mod strings;

/// Maximum value length accepted by string writes through this dispatcher.
/// Standalone storage callers have no network policy.
pub const MAX_STRING_SIZE: usize = crate::protocol::MAX_BULK_SIZE;

/// FerrumDB's per-MGET encoded reply budget, independent of request limits.
pub const MAX_RESPONSE_SIZE: usize = 32 * 1024 * 1024;

/// Consume a complete request. The reply owns its bytes, so the borrow of
/// the database ends before the caller encodes or writes the response.
pub fn execute(request: Frame, store: &mut Store) -> Frame {
    execute_with_runtime(request, store, None)
}

pub(crate) fn execute_with_runtime(
    request: Frame,
    store: &mut Store,
    runtime: Option<&Runtime>,
) -> Frame {
    let Frame::Array(items) = request else {
        return Frame::Error("ERR expected a command array".into());
    };
    let mut args = items.into_iter();
    let Some(Frame::BulkString(name)) = args.next() else {
        return Frame::Error("ERR expected a bulk string command name".into());
    };

    let delete = name.eq_ignore_ascii_case(b"DEL");
    let mget = name.eq_ignore_ascii_case(b"MGET");
    if delete || mget || name.eq_ignore_ascii_case(b"EXISTS") {
        if args.len() == 0 {
            return wrong_arity(if delete {
                "del"
            } else if mget {
                "mget"
            } else {
                "exists"
            });
        }
        // Borrow the request buffers. Validate even the last key before
        // calling delete_many, so a bad argument cannot cause a partial DEL.
        let mut keys = Vec::with_capacity(args.len());
        for arg in args.as_slice() {
            let Frame::BulkString(key) = arg else {
                return invalid_argument();
            };
            keys.push(key.as_slice());
        }
        if mget {
            return strings::mget(store, &keys, MAX_RESPONSE_SIZE);
        }
        let count = if delete {
            store.delete_many(&keys)
        } else {
            store.exists(&keys)
        };
        return key_count(count);
    }

    if !args
        .as_slice()
        .iter()
        .all(|arg| matches!(arg, Frame::BulkString(_)))
    {
        return invalid_argument();
    }

    if name.eq_ignore_ascii_case(b"PING") {
        match (args.next(), args.next()) {
            (None, _) => Frame::SimpleString("PONG".into()),
            (Some(message), None) => message,
            _ => wrong_arity("ping"),
        }
    } else if name.eq_ignore_ascii_case(b"ECHO") {
        match (args.next(), args.next()) {
            (Some(message), None) => message,
            _ => wrong_arity("echo"),
        }
    } else if name.eq_ignore_ascii_case(b"SET") {
        strings::set(store, args)
    } else if name.eq_ignore_ascii_case(b"MSET") {
        strings::mset(store, args)
    } else if name.eq_ignore_ascii_case(b"GET") {
        strings::get(store, args.as_slice())
    } else if name.eq_ignore_ascii_case(b"APPEND") {
        strings::append(store, args, MAX_STRING_SIZE)
    } else if name.eq_ignore_ascii_case(b"STRLEN") {
        strings::strlen(store, args.as_slice())
    } else if name.eq_ignore_ascii_case(b"DBSIZE") {
        if args.len() != 0 {
            return wrong_arity("dbsize");
        }
        key_count(store.len())
    } else if name.eq_ignore_ascii_case(b"INFO") {
        info::execute(args.as_slice(), store, runtime)
    } else if let Some(command) = integers::IntegerCommand::identify(&name) {
        command.execute(store, args)
    } else if let Some(command) = expiration::ExpirationCommand::identify(&name) {
        command.execute(store, args.as_slice())
    } else {
        // Never interpolate arbitrary command bytes into a single-line error.
        Frame::Error("ERR unknown command".into())
    }
}

fn key_count(count: usize) -> Frame {
    match i64::try_from(count) {
        Ok(n) => Frame::Integer(n),
        Err(_) => Frame::Error("ERR key count out of range".into()),
    }
}

fn storage_error(error: StorageError) -> Frame {
    let message = match error {
        StorageError::InvalidInteger => "ERR value is not an integer or out of range",
        StorageError::IntegerOverflow => "ERR increment or decrement would overflow",
        StorageError::LengthOverflow => "ERR string length exceeds limit",
        StorageError::OutOfMemory => "OOM command not allowed when used memory > 'maxmemory'.",
    };
    Frame::Error(message.into())
}

fn wrong_arity(command: &'static str) -> Frame {
    Frame::Error(format!(
        "ERR wrong number of arguments for '{command}' command"
    ))
}

fn invalid_argument() -> Frame {
    Frame::Error("ERR arguments must be bulk strings".into())
}

#[cfg(test)]
mod tests;
