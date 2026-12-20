//! Integer commands receive bulk-only arguments from the dispatcher.

use std::vec::IntoIter;

use super::{invalid_argument, wrong_arity};
use crate::protocol::Frame;
use crate::storage::{StorageError, Store, parse_integer};

pub(super) enum IntegerCommand {
    Incr,
    Decr,
    IncrBy,
    DecrBy,
}

impl IntegerCommand {
    pub(super) fn identify(name: &[u8]) -> Option<Self> {
        if name.eq_ignore_ascii_case(b"INCR") {
            Some(Self::Incr)
        } else if name.eq_ignore_ascii_case(b"DECR") {
            Some(Self::Decr)
        } else if name.eq_ignore_ascii_case(b"INCRBY") {
            Some(Self::IncrBy)
        } else if name.eq_ignore_ascii_case(b"DECRBY") {
            Some(Self::DecrBy)
        } else {
            None
        }
    }

    pub(super) fn execute(self, store: &mut Store, mut args: IntoIter<Frame>) -> Frame {
        let (name, arity) = match self {
            Self::Incr => ("incr", 1),
            Self::Decr => ("decr", 1),
            Self::IncrBy => ("incrby", 2),
            Self::DecrBy => ("decrby", 2),
        };
        if args.len() != arity {
            return wrong_arity(name);
        }
        let Some(Frame::BulkString(key)) = args.next() else {
            return invalid_argument();
        };

        let result = match self {
            Self::Incr => store.incr(key),
            Self::Decr => store.decr(key),
            Self::IncrBy | Self::DecrBy => {
                let Some(Frame::BulkString(bytes)) = args.next() else {
                    return invalid_argument();
                };
                let amount = match parse_integer(&bytes) {
                    Ok(amount) => amount,
                    Err(error) => return error_reply(error),
                };
                if matches!(self, Self::IncrBy) {
                    store.incr_by(key, amount)
                } else if amount == i64::MIN {
                    // Redis negates the decrement before adding it. Reject it
                    // here even when Store's direct subtraction would succeed.
                    return Frame::Error("ERR decrement would overflow".into());
                } else {
                    store.decr_by(key, amount)
                }
            }
        };
        result.map_or_else(error_reply, Frame::Integer)
    }
}

fn error_reply(error: StorageError) -> Frame {
    let message = match error {
        StorageError::InvalidInteger => "ERR value is not an integer or out of range",
        StorageError::IntegerOverflow => "ERR increment or decrement would overflow",
        // Only append can produce this variant today.
        StorageError::LengthOverflow => "ERR string length exceeds limit",
    };
    Frame::Error(message.into())
}
