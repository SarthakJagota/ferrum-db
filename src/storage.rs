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

use crate::persistence::codec::{Batch, Effect};
use std::collections::HashMap;
use std::collections::hash_map::Entry as MapEntry;

mod access;
mod deadlines;
mod eviction;
pub(crate) mod expiration;
use access::{AccessIndex, NodeId};
use deadlines::DeadlineIndex;
use expiration::{Clock, Removal};
use std::num::NonZeroU64;
mod memory;
mod stats;
mod strings;
pub use eviction::EvictionPolicy;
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
    expires_at: Option<NonZeroU64>,
    node: NodeId,
}

impl Entry {
    fn bytes(&self, key: &[u8]) -> usize {
        key.len() + self.value.len()
    }

    fn volatile_bytes(&self, key: &[u8]) -> usize {
        self.expires_at.map_or(0, |_| self.bytes(key))
    }
}

/// An in-memory store with case-sensitive, byte-for-byte key equality.
#[derive(Default)]
pub struct Store {
    entries: HashMap<Vec<u8>, Entry>,
    deadlines: DeadlineIndex,
    access: AccessIndex,
    accounting: Accounting,
    clock: Clock,
    effects: Option<Batch>,
    // Independent journal frames that must precede the command's own effects.
    prior_effects: Vec<Batch>,
    memory: memory::MemoryBudget,
}

// Commit a single pair through an already located slot. The caller records
// the peak once, when the whole public operation has completed.
fn write_entry(
    slot: MapEntry<'_, Vec<u8>, Entry>,
    value: Value,
    expires_at: Option<NonZeroU64>,
    accounting: &mut Accounting,
    deadlines: &mut DeadlineIndex,
    access: &mut AccessIndex,
    effects: &mut Option<Batch>,
) -> Option<Value> {
    match slot {
        MapEntry::Vacant(slot) => {
            let node = access.insert(slot.key());
            let stored = slot.insert_entry(Entry {
                value,
                expires_at,
                node,
            });
            deadlines.replace(stored.key(), None, expires_at);
            accounting.inserted(stored.key(), &stored.get().value);
            accounting.volatile_changed(0, stored.get().volatile_bytes(stored.key()));
            record_put(effects, stored.key(), stored.get());
            None
        }
        MapEntry::Occupied(mut slot) => {
            // The original key buffer remains owned by this slot.
            let node = slot.get().node;
            access.touch(node);
            let old = slot.insert(Entry {
                value,
                expires_at,
                node,
            });
            deadlines.replace(slot.key(), old.expires_at, expires_at);
            accounting.replaced(&old.value, &slot.get().value);
            accounting.volatile_changed(
                old.volatile_bytes(slot.key()),
                slot.get().volatile_bytes(slot.key()),
            );
            record_put(effects, slot.key(), slot.get());
            Some(old.value)
        }
    }
}

fn record_put(effects: &mut Option<Batch>, key: &[u8], entry: &Entry) {
    if let Some(batch) = effects {
        let Value::String(value) = &entry.value;
        batch.push(Effect::Put(key, value, entry.expires_at));
    }
}

impl Store {
    /// Create an empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a value, returning the previous value if the key was present.
    pub fn set(&mut self, key: Vec<u8>, value: Value) -> Option<Value> {
        self.expire_if_needed(&key, self.operation_time());
        self.set_live(key, value)
    }

    pub(crate) fn try_set(&mut self, key: Vec<u8>, value: Value) -> Result<(), StorageError> {
        let now = self.operation_time();
        self.expire_if_needed(&key, now);
        self.check_value_memory(&key, value.len(), now)?;
        self.set_live(key, value);
        Ok(())
    }

    fn set_live(&mut self, key: Vec<u8>, value: Value) -> Option<Value> {
        let old = write_entry(
            self.entries.entry(key),
            value,
            None,
            &mut self.accounting,
            &mut self.deadlines,
            &mut self.access,
            &mut self.effects,
        );
        self.accounting.observe_peak();
        old
    }

    /// Insert only when absent. Returns true if the key was created.
    pub fn set_if_absent(&mut self, key: Vec<u8>, value: Value) -> bool {
        self.expire_if_needed(&key, self.operation_time());
        let slot = self.entries.entry(key);
        if let MapEntry::Occupied(slot) = &slot {
            self.access.touch(slot.get().node);
            self.accounting.rejected();
            return false;
        }
        write_entry(
            slot,
            value,
            None,
            &mut self.accounting,
            &mut self.deadlines,
            &mut self.access,
            &mut self.effects,
        );
        self.accounting.observe_peak();
        true
    }

    /// Replace only when present. Returns true even for an identical replacement.
    pub fn set_if_present(&mut self, key: Vec<u8>, value: Value) -> bool {
        self.expire_if_needed(&key, self.operation_time());
        let Some(entry) = self.entries.get_mut(key.as_slice()) else {
            self.accounting.rejected();
            return false;
        };
        self.access.touch(entry.node);
        self.accounting
            .volatile_changed(entry.volatile_bytes(&key), 0);
        self.deadlines.replace(&key, entry.expires_at.take(), None);
        self.accounting.replaced(&entry.value, &value);
        entry.value = value;
        record_put(&mut self.effects, &key, entry);
        self.accounting.observe_peak();
        true
    }

    /// Borrow one result per requested key, preserving order, misses and duplicates.
    pub fn mget(&mut self, keys: &[&[u8]]) -> Vec<Option<&Value>> {
        // Finish all possible removals before lending any map references.
        if let Some(now) = self.operation_time() {
            for key in keys {
                self.expire_if_needed(key, Some(now));
            }
        }
        let (entries, access) = (&self.entries, &mut self.access);
        keys.iter()
            .map(|key| {
                let entry = entries.get(*key)?;
                access.touch(entry.node);
                Some(&entry.value)
            })
            .collect()
    }

    /// Apply complete pairs in order under one exclusive borrow. Last write wins.
    pub fn mset(&mut self, pairs: Vec<(Vec<u8>, Value)>) {
        self.apply_mset(pairs, self.operation_time());
    }

    fn apply_mset(&mut self, pairs: Vec<(Vec<u8>, Value)>, now: Option<u64>) {
        for (key, value) in pairs {
            self.expire_if_needed(&key, now);
            write_entry(
                self.entries.entry(key),
                value,
                None,
                &mut self.accounting,
                &mut self.deadlines,
                &mut self.access,
                &mut self.effects,
            );
        }
        self.accounting.observe_peak();
    }

    /// Delete each present key once, even if it is requested repeatedly.
    pub fn delete_many(&mut self, keys: &[&[u8]]) -> usize {
        let now = self.operation_time();
        keys.iter()
            .filter(|key| self.delete_at(key, now).is_some())
            .count()
    }

    /// Count present key occurrences, including duplicates.
    pub fn exists(&mut self, keys: &[&[u8]]) -> usize {
        let now = self.operation_time();
        keys.iter()
            .filter(|key| self.live_at(key, now).is_some())
            .count()
    }

    /// Borrow the stored value without allocating a key or copying the payload.
    pub fn get(&mut self, key: &[u8]) -> Option<&Value> {
        self.expire_if_needed(key, self.operation_time());
        let entry = self.entries.get(key)?;
        self.access.touch(entry.node);
        Some(&entry.value)
    }

    // Existence checks do not count as an access, as in Redis.
    fn live_at(&mut self, key: &[u8], now: Option<u64>) -> Option<&Entry> {
        self.expire_if_needed(key, now);
        self.entries.get(key)
    }

    /// Remove a key and transfer its value to the caller.
    pub fn delete(&mut self, key: &[u8]) -> Option<Value> {
        self.delete_at(key, self.operation_time())
    }

    fn delete_at(&mut self, key: &[u8], now: Option<u64>) -> Option<Value> {
        let (stored_key, entry) = self.remove_indexed_entry(key)?;
        let expired = now.is_some_and(|t| entry.due(t));
        let cause = if expired {
            Removal::Lazy
        } else {
            Removal::Explicit
        };
        self.accounting.removed(&stored_key, &entry, cause);
        (!expired).then_some(entry.value)
    }

    fn remove_indexed_entry(&mut self, key: &[u8]) -> Option<(Vec<u8>, Entry)> {
        let (stored_key, entry) = self.detach(key)?;
        if let Some(batch) = &mut self.effects {
            batch.push(Effect::Delete(&stored_key));
        }
        Some((stored_key, entry))
    }

    // Remove a record and all of its index entries. The caller still has to
    // record the effect and update the accounting.
    fn detach(&mut self, key: &[u8]) -> Option<(Vec<u8>, Entry)> {
        let (stored_key, entry) = self.entries.remove_entry(key)?;
        if let Some(deadline) = entry.expires_at {
            self.deadlines.remove(&stored_key, deadline);
        }
        self.access.remove(entry.node);
        Some((stored_key, entry))
    }

    /// Check whether this exact byte sequence is a key.
    pub fn contains_key(&mut self, key: &[u8]) -> bool {
        self.live_at(key, self.operation_time()).is_some()
    }

    /// Physical records, including expired keys not yet visited.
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
        self.deadlines = DeadlineIndex::default();
        self.access.clear();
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
        let stored = std::ptr::from_ref(&entry.value);
        assert!(std::ptr::eq(store.get(b"key").unwrap(), stored));
    }
}
