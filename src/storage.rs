//! Owned binary key-value storage, independent of transport and command syntax.
//!
//! ```
//! use ferrumdb::storage::{Store, Value};
//!
//! let mut store = Store::new();
//! let key = b"\0\xff\r\n";
//! let bytes = b"\x80\0data";
//! assert_eq!(store.set(key.to_vec(), Value::String(bytes.to_vec())), None);
//! assert_eq!(store.get(key), Some(&Value::String(bytes.to_vec())));
//!
//! let old = store.set(key.to_vec(), Value::String(Vec::new()));
//! assert_eq!(old, Some(Value::String(bytes.to_vec())));
//! assert_eq!(store.len(), 1);
//! assert_eq!(store.delete(key), Some(Value::String(Vec::new())));
//! assert_eq!(store.get(key), None);
//! ```
//!
//! ## Extended operations
//!
//! ```
//! use ferrumdb::storage::{StorageError, Store, Value};
//!
//! fn main() -> Result<(), StorageError> {
//!     let mut store = Store::new();
//!     let key = b"n".to_vec();
//!     assert!(store.set_if_absent(key.clone(), Value::String(b"7".to_vec())));
//!     assert!(store.set_if_present(key.clone(), Value::String(b"8".to_vec())));
//!     assert_eq!(store.incr(key.clone())?, 9);
//!     assert_eq!(store.decr(key.clone())?, 8);
//!     assert_eq!(store.incr_by(key.clone(), -2)?, 6);
//!     assert_eq!(store.decr_by(key.clone(), 6)?, 0);
//!
//!     store.mset(vec![(b"x".to_vec(), Value::String(Vec::new()))]);
//!     assert_eq!(store.append(b"x".to_vec(), vec![0, 255])?, 2);
//!     assert_eq!(store.strlen(b"x"), 2);
//!     let keys: &[&[u8]] = &[b"n", b"x", b"missing", b"n"];
//!     let replies = store.mget(keys);
//!     assert_eq!(replies[0], Some(&Value::String(b"0".to_vec())));
//!     assert_eq!(replies[2], None);
//!     assert_eq!(replies[3], replies[0]);
//!     assert_eq!(store.exists(keys), 3);
//!     assert_eq!(store.delete_many(keys), 2);
//!     Ok(())
//! }
//! ```

use std::collections::HashMap;
use std::collections::hash_map::Entry as MapEntry;

mod stats;
mod strings;
use stats::Accounting;
pub use stats::StorageStats;
pub use strings::StorageError;
pub(crate) use strings::parse_integer;

/// A database value. Strings hold arbitrary bytes, including invalid UTF-8.
#[derive(Debug, PartialEq, Eq)]
pub enum Value {
    String(Vec<u8>),
}

// Per-key metadata can live here independently of the value's type.
struct Entry {
    value: Value,
}

/// An in-memory store with case-sensitive, byte-for-byte key equality.
#[derive(Default)]
pub struct Store {
    entries: HashMap<Vec<u8>, Entry>,
    accounting: Accounting,
}

// Commit a single pair through an already located slot. The caller records
// the peak once, when the whole public operation has completed.
fn write_entry(
    slot: MapEntry<'_, Vec<u8>, Entry>,
    value: Value,
    accounting: &mut Accounting,
) -> Option<Value> {
    match slot {
        MapEntry::Vacant(slot) => {
            let stored = slot.insert_entry(Entry { value });
            accounting.inserted(stored.key(), &stored.get().value);
            None
        }
        MapEntry::Occupied(mut slot) => {
            // Only the value changes. An equal incoming key may have more spare bytes.
            let old = slot.insert(Entry { value });
            accounting.replaced(&old.value, &slot.get().value);
            Some(old.value)
        }
    }
}

impl Store {
    /// Create an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a value, returning the previous value if the key was present.
    pub fn set(&mut self, key: Vec<u8>, value: Value) -> Option<Value> {
        let old = write_entry(self.entries.entry(key), value, &mut self.accounting);
        self.accounting.observe_peak();
        old
    }

    /// Insert only when absent. Returns true if the key was created.
    pub fn set_if_absent(&mut self, key: Vec<u8>, value: Value) -> bool {
        let slot = self.entries.entry(key);
        if matches!(slot, MapEntry::Occupied(_)) {
            self.accounting.rejected();
            return false;
        }
        write_entry(slot, value, &mut self.accounting);
        self.accounting.observe_peak();
        true
    }

    /// Replace only when present. Returns true even for an identical replacement.
    pub fn set_if_present(&mut self, key: Vec<u8>, value: Value) -> bool {
        let Some(entry) = self.entries.get_mut(key.as_slice()) else {
            self.accounting.rejected();
            return false;
        };
        self.accounting.replaced(&entry.value, &value);
        entry.value = value;
        self.accounting.observe_peak();
        true
    }

    /// Borrow one result per requested key, preserving order, misses and duplicates.
    pub fn mget(&self, keys: &[&[u8]]) -> Vec<Option<&Value>> {
        keys.iter().map(|key| self.get(key)).collect()
    }

    /// Apply complete pairs in order under one exclusive borrow. Last write wins.
    pub fn mset(&mut self, pairs: Vec<(Vec<u8>, Value)>) {
        for (key, value) in pairs {
            write_entry(self.entries.entry(key), value, &mut self.accounting);
        }
        self.accounting.observe_peak();
    }

    /// Delete each present key once, even if it is requested repeatedly.
    pub fn delete_many(&mut self, keys: &[&[u8]]) -> usize {
        keys.iter().filter(|key| self.delete(key).is_some()).count()
    }

    /// Count present key occurrences, including duplicates.
    pub fn exists(&self, keys: &[&[u8]]) -> usize {
        keys.iter().filter(|key| self.contains_key(key)).count()
    }

    /// Borrow the stored value without allocating a key or copying the payload.
    pub fn get(&self, key: &[u8]) -> Option<&Value> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// Remove a key and transfer its value to the caller.
    pub fn delete(&mut self, key: &[u8]) -> Option<Value> {
        let (stored_key, entry) = self.entries.remove_entry(key)?;
        self.accounting.deleted(&stored_key, &entry.value);
        Some(entry.value)
    }

    /// Check whether this exact byte sequence is a key.
    pub fn contains_key(&self, key: &[u8]) -> bool {
        self.entries.contains_key(key)
    }

    /// Return the number of distinct keys.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return true if there are no keys.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drop all entries while retaining the map's allocation for reuse.
    pub fn clear(&mut self) {
        let count = self.entries.len();
        self.entries.clear();
        self.accounting.cleared(count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insertion_moves_the_key_and_payload_buffers_into_the_store() {
        let mut store = Store::new();
        let key = b"key".to_vec();
        let data = vec![0xff; 4096];
        let key_ptr = key.as_ptr();
        let data_ptr = data.as_ptr();

        assert_eq!(store.set(key, Value::String(data)), None);
        let (stored_key, entry) = store.entries.get_key_value(b"key".as_slice()).unwrap();
        let Value::String(bytes) = &entry.value;
        assert_eq!(stored_key.as_ptr(), key_ptr);
        assert_eq!(bytes.as_ptr(), data_ptr);
        assert!(std::ptr::eq(store.get(b"key").unwrap(), &entry.value));
    }
}
