//! Public expiration commands translate storage lifetimes into RESP integers.

use super::{invalid_argument, storage_error, wrong_arity};
use crate::protocol::Frame;
use crate::storage::expiration::{ExpireCondition, Lifetime, TimeError};
use crate::storage::{Store, parse_integer};

pub(super) enum ExpirationCommand {
    Expire,
    Pexpire,
    Ttl,
    Pttl,
    Persist,
}

impl ExpirationCommand {
    pub(super) fn identify(name: &[u8]) -> Option<Self> {
        [
            Self::Expire,
            Self::Pexpire,
            Self::Ttl,
            Self::Pttl,
            Self::Persist,
        ]
        .into_iter()
        .find(|command| name.eq_ignore_ascii_case(command.name().as_bytes()))
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Expire => "expire",
            Self::Pexpire => "pexpire",
            Self::Ttl => "ttl",
            Self::Pttl => "pttl",
            Self::Persist => "persist",
        }
    }

    pub(super) fn execute(self, store: &mut Store, args: &[Frame]) -> Frame {
        match self {
            Self::Expire | Self::Pexpire => self.set_deadline(store, args),
            Self::Ttl | Self::Pttl | Self::Persist => {
                if args.len() != 1 {
                    return wrong_arity(self.name());
                }
                let [Frame::BulkString(key)] = args else {
                    return invalid_argument();
                };
                if matches!(self, Self::Persist) {
                    return store.persist(key).map_or_else(
                        |error| self.time_error(error),
                        |removed| Frame::Integer(i64::from(removed)),
                    );
                }
                match store.lifetime(key) {
                    Ok(Lifetime::Missing) => Frame::Integer(-2),
                    Ok(Lifetime::Persistent) => Frame::Integer(-1),
                    Ok(Lifetime::Volatile { remaining_ms, .. }) => {
                        // Round half-seconds up without adding to the full millisecond count.
                        let remaining = if matches!(self, Self::Ttl) {
                            remaining_ms / 1000 + u64::from(remaining_ms % 1000 >= 500)
                        } else {
                            remaining_ms
                        };
                        match i64::try_from(remaining) {
                            Ok(value) => Frame::Integer(value),
                            Err(_) => Frame::Error("ERR remaining TTL is out of range".into()),
                        }
                    }
                    Err(error) => self.time_error(error),
                }
            }
        }
    }

    fn set_deadline(&self, store: &mut Store, args: &[Frame]) -> Frame {
        if args.len() < 2 {
            return wrong_arity(self.name());
        }
        let [
            Frame::BulkString(key),
            Frame::BulkString(duration),
            options @ ..,
        ] = args
        else {
            return invalid_argument();
        };
        let condition = match condition(options) {
            Ok(condition) => condition,
            Err(error) => return error,
        };
        let mut milliseconds = match parse_integer(duration) {
            Ok(value) => value,
            Err(error) => return storage_error(error),
        };
        if matches!(self, Self::Expire) {
            let Some(converted) = milliseconds.checked_mul(1000) else {
                return self.time_error(TimeError::DeadlineOutOfRange);
            };
            milliseconds = converted;
        }
        store
            .expire_after(key, milliseconds, condition)
            .map_or_else(
                |error| self.time_error(error),
                |applied| Frame::Integer(i64::from(applied)),
            )
    }

    fn time_error(&self, error: TimeError) -> Frame {
        time_error(self.name(), error)
    }
}

pub(super) fn time_error(command: &str, error: TimeError) -> Frame {
    let message = match error {
        TimeError::BeforeEpoch | TimeError::Overflow => "ERR expiration clock unavailable".into(),
        TimeError::DeadlineOutOfRange => format!("ERR invalid expire time in '{command}' command"),
    };
    Frame::Error(message)
}

fn condition(options: &[Frame]) -> Result<ExpireCondition, Frame> {
    let (mut nx, mut xx, mut gt, mut lt) = (false, false, false, false);
    for option in options {
        let Frame::BulkString(option) = option else {
            return Err(invalid_argument());
        };
        if option.eq_ignore_ascii_case(b"NX") {
            nx = true;
        } else if option.eq_ignore_ascii_case(b"XX") {
            xx = true;
        } else if option.eq_ignore_ascii_case(b"GT") {
            gt = true;
        } else if option.eq_ignore_ascii_case(b"LT") {
            lt = true;
        } else {
            return Err(Frame::Error("ERR unsupported expiration option".into()));
        }
    }
    if nx && (xx || gt || lt) {
        return Err(Frame::Error(
            "ERR NX and XX, GT or LT options at the same time are not compatible".into(),
        ));
    }
    if gt && lt {
        return Err(Frame::Error(
            "ERR GT and LT options at the same time are not compatible".into(),
        ));
    }
    Ok(if nx {
        ExpireCondition::Persistent
    } else if gt {
        ExpireCondition::Later
    } else if lt {
        ExpireCondition::Earlier {
            require_deadline: xx,
        }
    } else if xx {
        ExpireCondition::Volatile
    } else {
        ExpireCondition::Always
    })
}
