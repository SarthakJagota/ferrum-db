//! The budget is logical key and value bytes, using the existing accounting.
use super::expiration::Removal;
use super::{Batch, EvictionPolicy, StorageError, Store, Value};
use crate::persistence::codec::put_size;
use std::collections::HashSet;

const PRESSURE_BATCH: usize = 16;

#[derive(Default)]
pub(super) struct MemoryBudget {
    pub(super) limit: usize,
    pub(super) policy: EvictionPolicy,
    pub(super) rejections: u64,
}

/// The net effect of a write whose preconditions have already passed.
#[derive(Clone, Copy, Default)]
pub(super) struct WritePlan {
    /// Old value bytes that the write replaces.
    removed: usize,
    /// New value bytes, plus the key bytes of each new record.
    added: usize,
    /// Bytes of target records that would otherwise be eviction candidates.
    pub(super) protected: usize,
    /// Journal space that the write's own Put effects will need.
    pub(super) frame_bytes: usize,
    pub(super) frame_effects: u32,
}

impl WritePlan {
    pub(super) fn projected(&self, current: usize) -> Option<usize> {
        current.checked_sub(self.removed)?.checked_add(self.added)
    }

    fn reserve_put(&mut self, key: usize, value: usize) -> Option<()> {
        self.frame_bytes = self.frame_bytes.checked_add(put_size(key, value)?)?;
        self.frame_effects = self.frame_effects.checked_add(1)?;
        Some(())
    }
}

impl MemoryBudget {
    fn permits(&self, current: usize, plan: &WritePlan) -> bool {
        plan.projected(current)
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
    #[cfg(test)]
    pub(crate) fn set_memory_limit(&mut self, limit: usize) {
        self.set_memory_policy(limit, EvictionPolicy::NoEviction);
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
        let mut plan = WritePlan::default();
        let plan = plan
            .reserve_put(key.len(), new_len)
            .and_then(|()| self.charge(&mut plan, key, new_len))
            .map(|()| plan);
        self.admit_memory(plan, now, |candidate| candidate == key)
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
        let mut targets = HashSet::with_capacity(pairs.len());
        let mut plan = WritePlan::default();
        let plan = pairs
            .iter()
            .rev()
            .try_for_each(|(key, value)| {
                plan.reserve_put(key.len(), value.len())?;
                if targets.insert(key.as_slice()) {
                    self.charge(&mut plan, key, value.len())?;
                }
                Some(())
            })
            .map(|()| plan);
        self.admit_memory(plan, now, |candidate| targets.contains(candidate))?;
        self.apply_mset(pairs, None);
        Ok(())
    }

    // Add one target's final state to the plan.
    fn charge(&self, plan: &mut WritePlan, key: &[u8], new_len: usize) -> Option<()> {
        plan.added = plan.added.checked_add(new_len)?;
        if let Some(entry) = self.entries.get(key) {
            plan.removed = plan.removed.checked_add(entry.value.len())?;
            plan.protected = plan
                .protected
                .checked_add(self.evictable_bytes(key, entry))?;
        } else {
            plan.added = plan.added.checked_add(key.len())?;
        }
        Some(())
    }

    fn admit_memory(
        &mut self,
        plan: Option<WritePlan>,
        now: Option<u64>,
        is_target: impl Fn(&[u8]) -> bool,
    ) -> Result<(), StorageError> {
        let Some(plan) = plan else {
            return Err(self.reject_write());
        };
        if self.memory.permits(self.accounting.dataset_bytes(), &plan) {
            return Ok(());
        }
        if let Some(time) = now {
            // Targeted lazy expirations have already run at this timestamp.
            // The remaining due keys are disjoint from live targets, so the
            // planned delta still applies after deleting them.
            self.reclaim_for_memory(time);
            if self.memory.permits(self.accounting.dataset_bytes(), &plan) {
                return Ok(());
            }
        }
        // Selection is complete before the first removal, and nothing after it
        // can reject the write. Evictions therefore imply a committed write.
        let Some(victims) = self.plan_evictions(&plan, now, is_target) else {
            return Err(self.reject_write());
        };
        self.evict(victims, &plan, now);
        Ok(())
    }

    fn reject_write(&mut self) -> StorageError {
        self.memory.rejections = self.memory.rejections.saturating_add(1);
        StorageError::OutOfMemory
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
            self.prior_effects.extend(cleanup);
        }
    }

    pub(crate) fn take_prior_effects(&mut self) -> Vec<Batch> {
        std::mem::take(&mut self.prior_effects)
    }
}

#[cfg(test)]
mod tests;
