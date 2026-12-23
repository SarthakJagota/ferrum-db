use std::fmt;

use super::stats::Bytes;
use super::{MapEntry, Store, Value, record_put, write_entry};

/// A rejected storage operation leaves the logical contents unchanged.
#[derive(Debug, PartialEq, Eq)]
pub enum StorageError {
    /// The stored bytes are not a canonical signed 64-bit integer.
    InvalidInteger,
    /// The arithmetic result falls outside the signed 64-bit range.
    IntegerOverflow,
    /// The combined byte length cannot be represented by a Rust byte vector.
    LengthOverflow,
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInteger => "stored value is not a canonical signed 64-bit integer",
            Self::IntegerOverflow => "integer result is outside the signed 64-bit range",
            Self::LengthOverflow => "appended string exceeds the maximum byte vector length",
        })
    }
}

impl std::error::Error for StorageError {}

impl Store {
    /// Increment a decimal string by one, starting from zero if missing.
    pub fn incr(&mut self, key: Vec<u8>) -> Result<i64, StorageError> {
        self.incr_by(key, 1)
    }

    /// Decrement a decimal string by one, starting from zero if missing.
    pub fn decr(&mut self, key: Vec<u8>) -> Result<i64, StorageError> {
        self.decr_by(key, 1)
    }

    /// Add a signed amount to a decimal string, starting from zero if missing.
    pub fn incr_by(&mut self, key: Vec<u8>, amount: i64) -> Result<i64, StorageError> {
        self.update_integer(key, |n| n.checked_add(amount))
    }

    /// Subtract directly so even the minimum signed operand can be handled.
    pub fn decr_by(&mut self, key: Vec<u8>, amount: i64) -> Result<i64, StorageError> {
        self.update_integer(key, |n| n.checked_sub(amount))
    }

    fn update_integer(
        &mut self,
        key: Vec<u8>,
        calculate: impl FnOnce(i64) -> Option<i64>,
    ) -> Result<i64, StorageError> {
        self.expire_if_needed(&key, self.operation_time());
        let slot = self.entries.entry(key);
        let current = match &slot {
            MapEntry::Vacant(_) => Ok(0),
            MapEntry::Occupied(entry) => {
                let Value::String(bytes) = &entry.get().value;
                parse_integer(bytes)
            }
        };
        // Commit only after both checks, including for a previously absent key.
        let result = current
            .and_then(|n| calculate(n).ok_or(StorageError::IntegerOverflow))
            .inspect_err(|_| self.accounting.failed())?;
        let value = Value::String(result.to_string().into_bytes());
        let deadline = match &slot {
            MapEntry::Vacant(_) => None,
            MapEntry::Occupied(entry) => entry.get().expires_at,
        };
        write_entry(
            slot,
            value,
            deadline,
            &mut self.accounting,
            &mut self.deadlines,
            &mut self.effects,
        );
        self.accounting.observe_peak();
        Ok(result)
    }

    /// Append arbitrary bytes. A missing key takes ownership of the suffix.
    pub fn append(&mut self, key: Vec<u8>, suffix: Vec<u8>) -> Result<usize, StorageError> {
        self.expire_if_needed(&key, self.operation_time());
        self.append_live(key, suffix)
    }

    // The command layer supplies its length policy. strlen performs the
    // only expiration check, so validation and growth see the same record.
    pub(crate) fn append_if(
        &mut self,
        key: Vec<u8>,
        suffix: Vec<u8>,
        fits: impl FnOnce(usize, usize) -> bool,
    ) -> Result<Option<usize>, StorageError> {
        if !fits(self.strlen(&key), suffix.len()) {
            return Ok(None);
        }
        self.append_live(key, suffix).map(Some)
    }

    fn append_live(&mut self, key: Vec<u8>, suffix: Vec<u8>) -> Result<usize, StorageError> {
        let len = match self.entries.entry(key) {
            slot @ MapEntry::Vacant(_) => {
                let len = suffix.len();
                write_entry(
                    slot,
                    Value::String(suffix),
                    None,
                    &mut self.accounting,
                    &mut self.deadlines,
                    &mut self.effects,
                );
                len
            }
            MapEntry::Occupied(mut slot) => {
                let Value::String(bytes) = &mut slot.get_mut().value;
                let len = appended_length(bytes.len(), suffix.len())
                    .inspect_err(|_| self.accounting.failed())?;
                let before = Bytes::of(bytes);
                bytes.extend_from_slice(&suffix);
                self.accounting.changed(before, Bytes::of(bytes));
                record_put(&mut self.effects, slot.key(), slot.get());
                len
            }
        };
        self.accounting.observe_peak();
        Ok(len)
    }

    /// Return the byte length, or zero for a missing key.
    pub fn strlen(&mut self, key: &[u8]) -> usize {
        match self.get(key) {
            Some(Value::String(bytes)) => bytes.len(),
            None => 0,
        }
    }
}

pub(crate) fn parse_integer(bytes: &[u8]) -> Result<i64, StorageError> {
    // The longest representation is i64::MIN. Restrict the prefix before
    // parsing because Rust also accepts a leading plus, leading zeros and -0.
    if bytes.len() > 20 || !matches!(bytes, b"0" | [b'1'..=b'9', ..] | [b'-', b'1'..=b'9', ..]) {
        return Err(StorageError::InvalidInteger);
    }
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(StorageError::InvalidInteger)
}

fn appended_length(current: usize, additional: usize) -> Result<usize, StorageError> {
    current
        .checked_add(additional)
        .filter(|&len| len <= isize::MAX as usize)
        .ok_or(StorageError::LengthOverflow)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_check_handles_vector_and_usize_limits_without_allocating() {
        let max = isize::MAX as usize;
        assert_eq!(appended_length(max - 1, 1), Ok(max));
        assert_eq!(appended_length(max, 1), Err(StorageError::LengthOverflow));
        assert_eq!(
            appended_length(usize::MAX, 1),
            Err(StorageError::LengthOverflow)
        );
    }

    #[test]
    fn append_moves_a_new_payload_and_reuses_its_spare_capacity() {
        let mut store = Store::new();
        let mut bytes = Vec::with_capacity(16);
        bytes.push(1);
        let pointer = bytes.as_ptr();
        assert_eq!(store.append(vec![], bytes), Ok(1));
        assert_eq!(store.append(vec![], vec![2, 3]), Ok(3));
        let Some(Value::String(data)) = store.get(b"") else {
            panic!("missing appended value");
        };
        assert_eq!(data.as_ptr(), pointer);
        assert_eq!(data, &[1, 2, 3]);
    }
}
