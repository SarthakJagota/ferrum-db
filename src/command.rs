//! Execute complete RESP2 requests without depending on a socket.

use crate::protocol::Frame;
use crate::storage::{Store, Value};

/// Consume a complete request. The reply owns its bytes, so the borrow of
/// the database ends before the caller encodes or writes the response.
pub fn execute(request: Frame, store: &mut Store) -> Frame {
    let Frame::Array(items) = request else {
        return Frame::Error("ERR expected a command array".into());
    };
    let mut args = items.into_iter();
    let Some(Frame::BulkString(name)) = args.next() else {
        return Frame::Error("ERR expected a bulk string command name".into());
    };

    let delete = name.eq_ignore_ascii_case(b"DEL");
    if delete || name.eq_ignore_ascii_case(b"EXISTS") {
        if args.len() == 0 {
            return wrong_arity(if delete { "del" } else { "exists" });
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
        let count = if delete {
            store.delete_many(&keys)
        } else {
            store.exists(&keys)
        };
        // Both counts are bounded by the number of arguments in the frame.
        return match i64::try_from(count) {
            Ok(n) => Frame::Integer(n),
            Err(_) => Frame::Error("ERR key count out of range".into()),
        };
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
        let (Some(Frame::BulkString(key)), Some(Frame::BulkString(value)), None) =
            (args.next(), args.next(), args.next())
        else {
            return wrong_arity("set");
        };
        store.set(key, Value::String(value));
        Frame::SimpleString("OK".into())
    } else if name.eq_ignore_ascii_case(b"GET") {
        let [Frame::BulkString(key)] = args.as_slice() else {
            return wrong_arity("get");
        };
        match store.get(key) {
            Some(Value::String(bytes)) => Frame::BulkString(bytes.clone()),
            None => Frame::NullBulkString,
        }
    } else {
        // Never interpolate arbitrary command bytes into a single-line error.
        Frame::Error("ERR unknown command".into())
    }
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
