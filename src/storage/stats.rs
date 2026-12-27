//! Per-store measurements. Only buffers currently owned by the map contribute.

use super::{EvictionPolicy, Store, Value};

#[cfg(test)]
mod tests;

/// A detached, constant-time snapshot. Counts and capacities exclude map
/// bookkeeping, allocator overhead and buffers owned by the caller.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StorageStats {
    /// Distinct keys (the current number of map entries).
    pub key_count: usize,
    /// Stored entries with a deadline, including unvisited expired keys.
    pub volatile_keys: usize,
    /// Deadline removals, including immediate expiration during assignment.
    pub expired_keys: u64,
    /// Deadline removals caused by a later keyed access.
    pub lazy_expirations: u64,
    /// Deadline removals performed by scheduled maintenance.
    pub active_expirations: u64,
    /// Scheduled cycles that sampled a clock with a nonempty index.
    pub expiration_cycles: u64,
    /// Scheduled cycles skipped because the wall clock was unavailable.
    pub expiration_clock_errors: u64,
    /// Current index entries. Each stored volatile key has one.
    pub expiration_index_entries: usize,
    /// Retained allocation capacity of the index's duplicate key buffers.
    /// Excludes tree nodes, allocator overhead and the primary key buffers.
    pub expiration_index_key_capacity_bytes: usize,
    /// Sum of stored key lengths in bytes.
    pub key_bytes: usize,
    /// Sum of stored payload lengths in bytes.
    pub value_bytes: usize,
    /// Sum of capacities of the retained key vectors, in bytes.
    pub key_capacity_bytes: usize,
    /// Sum of capacities of the retained payload vectors, in bytes.
    pub value_capacity_bytes: usize,
    /// Largest logical dataset at the end of any public operation.
    pub peak_dataset_bytes: usize,
    /// Current map capacity in entries, not bytes.
    pub map_capacity: usize,
    /// Applied key writes, including identical writes and empty appends.
    pub successful_writes: u64,
    /// Removed keys, including those removed by clear.
    pub successful_deletions: u64,
    /// Conditional writes that did not satisfy their precondition.
    pub rejected_conditional_writes: u64,
    /// Mutations that returned a non-budget storage error.
    pub failed_mutations: u64,
    /// Logical dataset limit in bytes. Zero means unlimited.
    pub maxmemory: usize,
    /// What happens when a write would exceed the limit.
    pub maxmemory_policy: EvictionPolicy,
    /// Writes rejected because the policy could not make enough room.
    pub memory_rejections: u64,
    /// Due keys reclaimed while attempting a write under pressure.
    pub memory_pressure_expirations: u64,
    /// Live keys removed by the eviction policy. Expirations and explicit
    /// deletions are counted separately.
    pub evicted_keys: u64,
    /// Logical bytes of keys that have a deadline.
    pub volatile_bytes: usize,
    /// Keys in the LRU or LFU index. Zero for the other policies.
    pub eviction_index_entries: usize,
    /// Retained capacity of that index's duplicate key buffers.
    pub eviction_index_key_capacity_bytes: usize,
}

impl StorageStats {
    /// Stored keys without a deadline.
    pub fn persistent_keys(&self) -> usize {
        self.key_count - self.volatile_keys
    }

    /// Logical key and payload bytes.
    pub fn dataset_bytes(&self) -> usize {
        self.key_bytes + self.value_bytes
    }

    /// Remaining logical budget. Zero also represents the unlimited sentinel.
    pub fn available_memory_bytes(&self) -> usize {
        self.maxmemory.saturating_sub(self.dataset_bytes())
    }

    pub fn memory_over_budget(&self) -> bool {
        self.maxmemory != 0 && self.dataset_bytes() > self.maxmemory
    }

    /// Combined byte capacity of all retained key and payload vectors.
    pub fn buffer_capacity_bytes(&self) -> usize {
        self.key_capacity_bytes + self.value_capacity_bytes
    }

    /// Unused space inside retained byte vectors.
    pub fn spare_capacity_bytes(&self) -> usize {
        self.buffer_capacity_bytes() - self.dataset_bytes()
    }
}

impl Store {
    /// Copy the measurements without visiting entries or borrowing payloads.
    pub fn stats(&self) -> StorageStats {
        let a = &self.accounting;
        StorageStats {
            key_count: self.entries.len(),
            volatile_keys: self.deadlines.len,
            expired_keys: a.expired,
            lazy_expirations: a.lazy,
            active_expirations: a.active,
            expiration_cycles: a.expiration_cycles,
            expiration_clock_errors: a.expiration_clock_errors,
            expiration_index_entries: self.deadlines.len,
            expiration_index_key_capacity_bytes: self.deadlines.key_capacity,
            map_capacity: self.entries.capacity(),
            key_bytes: a.keys.len,
            value_bytes: a.values.len,
            key_capacity_bytes: a.keys.capacity,
            value_capacity_bytes: a.values.capacity,
            peak_dataset_bytes: a.peak,
            successful_writes: a.writes,
            successful_deletions: a.deletions,
            rejected_conditional_writes: a.rejected,
            failed_mutations: a.failed,
            maxmemory: self.memory.limit,
            memory_rejections: self.memory.rejections,
            memory_pressure_expirations: a.pressure,
            maxmemory_policy: self.memory.policy,
            evicted_keys: a.evicted,
            volatile_bytes: a.volatile,
            eviction_index_entries: self.access.len,
            eviction_index_key_capacity_bytes: self.access.key_capacity,
        }
    }
}

// Each nonempty allocation occupies disjoint addressable bytes. For Vec<u8>
// the live sums fit usize. Subtract old contributions before adding new ones.
// Only the lifetime event counts can saturate.
#[derive(Default)]
pub(super) struct Accounting {
    keys: Bytes,
    values: Bytes,
    volatile: usize,
    peak: usize,
    expired: u64,
    lazy: u64,
    active: u64,
    pressure: u64,
    evicted: u64,
    pub(super) expiration_cycles: u64,
    pub(super) expiration_clock_errors: u64,
    writes: u64,
    deletions: u64,
    rejected: u64,
    failed: u64,
}

#[derive(Default)]
pub(super) struct Bytes {
    len: usize,
    capacity: usize,
}

impl Bytes {
    pub(super) fn of(bytes: &Vec<u8>) -> Self {
        Self {
            len: bytes.len(),
            capacity: bytes.capacity(),
        }
    }

    fn add(&mut self, bytes: Self) {
        self.len += bytes.len;
        self.capacity += bytes.capacity;
    }

    fn remove(&mut self, bytes: Self) {
        self.len -= bytes.len;
        self.capacity -= bytes.capacity;
    }
}

impl Value {
    fn usage(&self) -> Bytes {
        match self {
            Self::String(bytes) => Bytes::of(bytes),
        }
    }
}

impl Accounting {
    pub(super) fn reset_recovery_events(&mut self) {
        *self = Self {
            keys: std::mem::take(&mut self.keys),
            values: std::mem::take(&mut self.values),
            volatile: self.volatile,
            ..Self::default()
        };
        self.observe_peak();
    }

    pub(super) fn inserted(&mut self, key: &Vec<u8>, value: &Value) {
        self.keys.add(Bytes::of(key));
        self.changed(Bytes::default(), value.usage());
    }

    pub(super) fn replaced(&mut self, old: &Value, new: &Value) {
        self.changed(old.usage(), new.usage());
    }

    pub(super) fn changed(&mut self, old: Bytes, new: Bytes) {
        self.values.remove(old);
        self.values.add(new);
        self.wrote();
    }

    pub(super) fn wrote(&mut self) {
        self.writes = self.writes.saturating_add(1);
    }

    // Separate from per-key updates so mset observes only its final state.
    pub(super) fn dataset_bytes(&self) -> usize {
        self.keys.len + self.values.len
    }

    // Key and value bytes of volatile entries. These totals bound what the
    // volatile-ttl policy can free without walking the deadline index.
    pub(super) fn volatile_bytes(&self) -> usize {
        self.volatile
    }

    pub(super) fn volatile_changed(&mut self, old: usize, new: usize) {
        self.volatile = self.volatile - old + new;
    }

    pub(super) fn observe_peak(&mut self) {
        self.peak = self.peak.max(self.keys.len + self.values.len);
    }

    pub(super) fn removed(&mut self, key: &Vec<u8>, entry: &super::Entry, cause: super::Removal) {
        self.keys.remove(Bytes::of(key));
        self.values.remove(entry.value.usage());
        self.volatile -= entry.volatile_bytes(key);
        match cause {
            super::Removal::Explicit => self.deletions = self.deletions.saturating_add(1),
            super::Removal::Evicted => self.evicted = self.evicted.saturating_add(1),
            super::Removal::Immediate => self.record_expiration(),
            super::Removal::Lazy => {
                self.record_expiration();
                self.lazy = self.lazy.saturating_add(1);
            }
            super::Removal::MemoryPressure => {
                self.record_expiration();
                self.pressure = self.pressure.saturating_add(1);
            }
            super::Removal::Active => {
                self.record_expiration();
                self.active = self.active.saturating_add(1);
            }
        }
    }

    pub(super) fn record_expiration(&mut self) {
        self.expired = self.expired.saturating_add(1);
    }

    pub(super) fn cleared(&mut self, count: usize) {
        self.keys = Bytes::default();
        self.values = Bytes::default();
        self.volatile = 0;
        self.deletions = self.deletions.saturating_add(count as u64);
    }

    pub(super) fn rejected(&mut self) {
        self.rejected = self.rejected.saturating_add(1);
    }

    pub(super) fn failed(&mut self) {
        self.failed = self.failed.saturating_add(1);
    }
}
