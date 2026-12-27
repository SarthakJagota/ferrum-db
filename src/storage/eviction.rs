//! Choose and remove victims for a write that has passed every other check.
use super::access::{AccessIndex, Tracking};
use super::expiration::Removal;
use super::memory::WritePlan;
use super::{Batch, Entry, Store};
use crate::persistence::codec::Effect;

/// What to do when a write would grow the dataset beyond its budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvictionPolicy {
    /// Reject the write and keep all live keys.
    #[default]
    NoEviction,
    /// Evict the least recently used key.
    AllKeysLru,
    /// Evict the least frequently used key, then the least recently used.
    AllKeysLfu,
    /// Evict the earliest deadline, then the lowest key in byte order.
    VolatileTtl,
}

impl EvictionPolicy {
    pub const ALL: [Self; 4] = [
        Self::NoEviction,
        Self::AllKeysLru,
        Self::AllKeysLfu,
        Self::VolatileTtl,
    ];

    /// The Redis configuration name.
    pub fn name(self) -> &'static str {
        match self {
            Self::NoEviction => "noeviction",
            Self::AllKeysLru => "allkeys-lru",
            Self::AllKeysLfu => "allkeys-lfu",
            Self::VolatileTtl => "volatile-ttl",
        }
    }

    /// Match a configuration name, ignoring ASCII case.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|policy| name.eq_ignore_ascii_case(policy.name()))
    }

    fn tracking(self) -> Tracking {
        match self {
            Self::NoEviction | Self::VolatileTtl => Tracking::Off,
            Self::AllKeysLru => Tracking::Recency,
            Self::AllKeysLfu => Tracking::Frequency,
        }
    }
}

impl Store {
    /// Install a budget and policy. Existing keys enter a new access index in
    /// byte order, as if each had been used once.
    pub(crate) fn set_memory_policy(&mut self, limit: usize, policy: EvictionPolicy) {
        self.memory.limit = limit;
        self.memory.policy = policy;
        let tracking = if limit == 0 {
            Tracking::Off
        } else {
            policy.tracking()
        };
        if tracking == Tracking::Off && !self.access.enabled() {
            return;
        }
        self.access = AccessIndex::new(tracking);
        let mut entries: Vec<_> = self.entries.iter_mut().collect();
        entries.sort_unstable_by_key(|(key, _)| *key);
        for (key, entry) in entries {
            entry.node = self.access.insert(key);
        }
    }

    /// Bytes this entry contributes to the current policy's candidates.
    pub(super) fn evictable_bytes(&self, key: &[u8], entry: &Entry) -> usize {
        match self.memory.policy {
            EvictionPolicy::NoEviction => 0,
            EvictionPolicy::AllKeysLru | EvictionPolicy::AllKeysLfu => entry.bytes(key),
            EvictionPolicy::VolatileTtl => entry.volatile_bytes(key),
        }
    }

    /// Select enough victims for the plan, or none if that is impossible.
    /// Nothing changes here, so a write that cannot fit has no side effects.
    pub(super) fn plan_evictions(
        &self,
        plan: &WritePlan,
        now: Option<u64>,
        is_target: impl Fn(&[u8]) -> bool,
    ) -> Option<Vec<Vec<u8>>> {
        let current = self.accounting.dataset_bytes();
        let candidates = match self.memory.policy {
            EvictionPolicy::NoEviction => return None,
            EvictionPolicy::AllKeysLru | EvictionPolicy::AllKeysLfu => current,
            EvictionPolicy::VolatileTtl => self.accounting.volatile_bytes(),
        };
        let shortfall = plan.projected(current)?.checked_sub(self.memory.limit)?;
        // The totals decide feasibility without visiting any candidate.
        if candidates.checked_sub(plan.protected)? < shortfall {
            return None;
        }

        let is_due = |entry: &Entry| now.is_some_and(|time| entry.due(time));
        let entry = |key: &[u8]| self.entries.get(key).expect("indexed key is missing");
        // Prefer keys that have already expired to live ones.
        let expired = self
            .deadlines
            .records()
            .map(|(_, key)| key.as_slice())
            .take_while(|key| is_due(entry(key)));
        let ranked: Box<dyn Iterator<Item = &[u8]>> =
            if self.memory.policy == EvictionPolicy::VolatileTtl {
                Box::new(self.deadlines.records().map(|(_, key)| key.as_slice()))
            } else {
                Box::new(self.access.victims())
            };
        let live = ranked.filter(|key| !is_due(entry(key)));

        let mut victims = Vec::new();
        let mut freed = 0;
        for key in expired.chain(live) {
            let bytes = entry(key).bytes(key);
            // Removing an empty key with an empty value would free nothing.
            if bytes == 0 || is_target(key) {
                continue;
            }
            victims.push(key.to_vec());
            freed += bytes;
            if freed >= shortfall {
                return Some(victims);
            }
        }
        None
    }

    pub(super) fn evict(&mut self, victims: Vec<Vec<u8>>, plan: &WritePlan, now: Option<u64>) {
        for key in victims {
            let (stored, entry) = self.detach(&key).expect("planned victim is missing");
            self.record_victim(&stored, plan);
            let cause = if now.is_some_and(|time| entry.due(time)) {
                Removal::MemoryPressure
            } else {
                Removal::Evicted
            };
            self.accounting.removed(&stored, &entry, cause);
        }
    }

    // Share the write's journal frame, so recovery sees both or neither. Only
    // when the format limit would be exceeded do deletions go in earlier
    // frames. A crash between those frames can lose victims early but can
    // never bring one back beside the new write.
    fn record_victim(&mut self, key: &[u8], plan: &WritePlan) {
        let Some(command) = &mut self.effects else {
            return;
        };
        if command.can_add_delete(key.len(), plan.frame_bytes, plan.frame_effects) {
            command.push(Effect::Delete(key));
            return;
        }
        if !self
            .prior_effects
            .last()
            .is_some_and(|batch| batch.can_add_delete(key.len(), 0, 0))
        {
            self.prior_effects.push(Batch::default());
        }
        if let Some(batch) = self.prior_effects.last_mut() {
            batch.push(Effect::Delete(key));
        }
    }
}

#[cfg(test)]
mod tests;
