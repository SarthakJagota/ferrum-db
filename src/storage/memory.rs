//! The budget is logical key and value bytes, using the existing accounting.
use super::expiration::Removal;
use super::{Batch, StorageError, Store, Value};
use std::collections::HashSet;

const PRESSURE_BATCH: usize = 16;

#[derive(Default)]
pub(super) struct MemoryBudget {
    pub(super) limit: usize,
    pub(super) rejections: u64,
}

impl MemoryBudget {
    fn permits(&self, current: usize, change: Option<(usize, usize)>) -> bool {
        let Some((removed, added)) = change else {
            return false;
        };
        current
            .checked_sub(removed)
            .and_then(|bytes| bytes.checked_add(added))
            .is_some_and(|projected| projected <= self.limit || projected <= current)
    }
}

impl Value {
    pub(super) fn len(&self) -> usize {
        let Self::String(bytes) = self;
        bytes.len()
    }
}

impl Store {
    pub(crate) fn set_memory_limit(&mut self, limit: usize) {
        self.memory.limit = limit;
    }

    pub(super) fn check_value_memory(
        &mut self,
        key: &[u8],
        new_len: usize,
        now: Option<u64>,
    ) -> Result<(), StorageError> {
        if self.memory.limit == 0 {
            return Ok(());
        }
        let change = match self.entries.get(key) {
            Some(entry) => Some((entry.value.len(), new_len)),
            None => key.len().checked_add(new_len).map(|bytes| (0, bytes)),
        };
        self.admit_memory(change, now)
    }

    pub(crate) fn try_mset(&mut self, pairs: Vec<(Vec<u8>, Value)>) -> Result<(), StorageError> {
        if self.memory.limit == 0 {
            self.mset(pairs);
            return Ok(());
        }
        let now = self.operation_time();
        for (key, _) in &pairs {
            self.expire_if_needed(key, now);
        }

        // Walk backward to charge only the last value for each binary key.
        // Keep the original order for application and journal recording.
        let mut seen = HashSet::with_capacity(pairs.len());
        let change =
            pairs
                .iter()
                .rev()
                .try_fold((0usize, 0usize), |(removed, added), (key, value)| {
                    if !seen.insert(key.as_slice()) {
                        return Some((removed, added));
                    }
                    let (old, new_key) = self
                        .entries
                        .get(key.as_slice())
                        .map_or((0, key.len()), |entry| (entry.value.len(), 0));
                    Some((
                        removed.checked_add(old)?,
                        added.checked_add(new_key)?.checked_add(value.len())?,
                    ))
                });
        self.admit_memory(change, now)?;
        self.apply_mset(pairs, None);
        Ok(())
    }

    fn admit_memory(
        &mut self,
        change: Option<(usize, usize)>,
        now: Option<u64>,
    ) -> Result<(), StorageError> {
        if self.memory.permits(self.accounting.dataset_bytes(), change) {
            return Ok(());
        }
        if let Some(time) = now {
            // Targeted lazy expirations have already run at this timestamp.
            // The remaining due keys are disjoint from live targets, so the
            // planned delta still applies after deleting them.
            self.reclaim_for_memory(time);
            if self.memory.permits(self.accounting.dataset_bytes(), change) {
                return Ok(());
            }
        }
        self.memory.rejections = self.memory.rejections.saturating_add(1);
        Err(StorageError::OutOfMemory)
    }

    fn reclaim_for_memory(&mut self, now: u64) {
        if self.effects.is_none() {
            self.expire_due_at(now, PRESSURE_BATCH, Removal::MemoryPressure);
            return;
        }
        // Reserve a separate journal frame. A maximum-sized command still
        // has its full frame budget after these independent deletions.
        let command = self.effects.replace(Batch::default());
        let removed = self.expire_due_at(now, PRESSURE_BATCH, Removal::MemoryPressure);
        let cleanup = std::mem::replace(&mut self.effects, command);
        if removed != 0 {
            self.pressure_effects = cleanup;
        }
    }

    pub(crate) fn take_pressure_effects(&mut self) -> Option<Batch> {
        self.pressure_effects.take()
    }
}

#[cfg(test)]
mod tests;
