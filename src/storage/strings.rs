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
    /// The logical dataset would exceed its configured limit.
    OutOfMemory,
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInteger => "stored value is not a canonical signed 64-bit integer",
            Self::IntegerOverflow => "integer result is outside the signed 64-bit range",
            Self::LengthOverflow => "appended string exceeds the maximum byte vector length",
            Self::OutOfMemory => "database memory budget exceeded",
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
        let now = self.operation_time();
        self.expire_if_needed(&key, now);
        let entry = self.entries.get(key.as_slice());
        let current = entry.map_or(Ok(0), |entry| {
            let Value::String(bytes) = &entry.value;
            parse_integer(bytes)
        });
        let deadline = entry.and_then(|entry| entry.expires_at);
        let result = current
            .and_then(|n| calculate(n).ok_or(StorageError::IntegerOverflow))
            .inspect_err(|_| {
                self.accounting.failed();
                if let Some(entry) = entry {
                    self.access.touch(entry.node);
                }
            })?;
        let bytes = result.to_string().into_bytes();
        self.check_value_memory(&key, bytes.len(), now)?;
        write_entry(
            self.entries.entry(key),
            Value::String(bytes),
            deadline,
            &mut self.accounting,
            &mut self.deadlines,
            &mut self.access,
            &mut self.effects,
        );
        self.accounting.observe_peak();
        Ok(result)
    }

    /// Append arbitrary bytes. A missing key takes ownership of the suffix.
    pub fn append(&mut self, key: Vec<u8>, suffix: Vec<u8>) -> Result<usize, StorageError> {
        self.append_if(key, suffix, |_, _| true)
            .map(|result| result.expect("unrestricted append length predicate"))
    }

    pub(crate) fn append_if(
        &mut self,
        key: Vec<u8>,
        suffix: Vec<u8>,
        fits: impl FnOnce(usize, usize) -> bool,
    ) -> Result<Option<usize>, StorageError> {
        let now = self.operation_time();
        self.expire_if_needed(&key, now);
        let entry = self.entries.get(key.as_slice());
        let old_len = entry.map_or(0, |entry| entry.value.len());
        if !fits(old_len, suffix.len()) {
            if let Some(entry) = entry {
                self.access.touch(entry.node);
            }
            return Ok(None);
        }
        let len =
            appended_length(old_len, suffix.len()).inspect_err(|_| self.accounting.failed())?;
        self.check_value_memory(&key, len, now)?;
        match self.entries.entry(key) {
            slot @ MapEntry::Vacant(_) => {
                write_entry(
                    slot,
                    Value::String(suffix),
                    None,
                    &mut self.accounting,
                    &mut self.deadlines,
                    &mut self.access,
                    &mut self.effects,
                );
            }
            MapEntry::Occupied(mut slot) => {
                self.access.touch(slot.get().node);
                let volatile = slot.get().volatile_bytes(slot.key());
                let Value::String(bytes) = &mut slot.get_mut().value;
                let before = Bytes::of(bytes);
                bytes.extend_from_slice(&suffix);
                self.accounting.changed(before, Bytes::of(bytes));
                self.accounting
                    .volatile_changed(volatile, slot.get().volatile_bytes(slot.key()));
                record_put(&mut self.effects, slot.key(), slot.get());
            }
        }
        self.accounting.observe_peak();
        Ok(Some(len))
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
