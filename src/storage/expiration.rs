//! Absolute Unix milliseconds. Operational timeouts still use Instant.
use super::deadlines::DeadlineIndex;
use super::stats::Accounting;
use super::{Batch, Effect, Entry, StorageError, Store, Value, write_entry};
use std::num::NonZeroU64;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeError {
    BeforeEpoch,
    Overflow,
    DeadlineOutOfRange,
}

fn unix_ms(time: SystemTime) -> Result<u64, TimeError> {
    let elapsed = time
        .duration_since(UNIX_EPOCH)
        .map_err(|_| TimeError::BeforeEpoch)?;
    elapsed
        .as_millis()
        .try_into()
        .map_err(|_| TimeError::Overflow)
}

// Production has one zero-sized variant. The test variant can advance on
// each observation to expose accidental clock reads inside a command.
#[derive(Default)]
pub(super) enum Clock {
    #[default]
    System,
    #[cfg(test)]
    Manual {
        now: std::sync::Arc<std::sync::atomic::AtomicU64>,
        step: u64,
    },
}

impl Clock {
    fn now(&self) -> Result<u64, TimeError> {
        match self {
            Self::System => unix_ms(SystemTime::now()),
            #[cfg(test)]
            Self::Manual { now, step } => {
                use std::sync::atomic::Ordering::Relaxed;
                now.try_update(Relaxed, Relaxed, |n| n.checked_add(*step))
                    .map_err(|_| TimeError::Overflow)
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Lifetime {
    Missing,
    Persistent,
    Volatile { deadline_ms: u64, remaining_ms: u64 },
}

#[cfg(test)]
pub(crate) enum Expiry {
    At(u64),
    After(u64),
    Remove,
}

pub(crate) enum ExpireCondition {
    Always,
    Persistent,
    Volatile,
    Later,
    Earlier { require_deadline: bool },
}

pub(crate) enum SetCondition {
    Always,
    IfMissing,
    IfPresent,
}

pub(crate) enum SetError {
    Time(TimeError),
    Memory(StorageError),
}

impl From<TimeError> for SetError {
    fn from(error: TimeError) -> Self {
        Self::Time(error)
    }
}

pub(crate) enum SetExpiry {
    Clear,
    Keep,
    After(i64),
    At(i64),
}

fn relative_deadline(now: u64, milliseconds: i64) -> Result<i64, TimeError> {
    i64::try_from(now)
        .map_err(|_| TimeError::Overflow)?
        .checked_add(milliseconds)
        .ok_or(TimeError::DeadlineOutOfRange)
}

impl ExpireCondition {
    fn accepts(self, current: Option<NonZeroU64>, proposed: Option<NonZeroU64>) -> bool {
        match self {
            Self::Always => true,
            Self::Persistent => current.is_none(),
            Self::Volatile => current.is_some(),
            Self::Later => current.is_some() && proposed > current,
            Self::Earlier { require_deadline } => match current {
                Some(_) => proposed < current,
                None => !require_deadline,
            },
        }
    }
}

fn update_deadline(
    entry: &mut Entry,
    key: &[u8],
    deadlines: &mut DeadlineIndex,
    accounting: &mut Accounting,
    deadline: Option<NonZeroU64>,
    effects: &mut Option<Batch>,
) {
    if entry.expires_at != deadline
        && let Some(batch) = effects
    {
        batch.push(Effect::Deadline(key, deadline));
    }
    deadlines.replace(key, entry.expires_at, deadline);
    let before = entry.volatile_bytes(key);
    entry.expires_at = deadline;
    accounting.volatile_changed(before, entry.volatile_bytes(key));
}

#[derive(Clone, Copy)]
pub(super) enum Removal {
    Explicit,
    Immediate,
    Lazy,
    Active,
    MemoryPressure,
    Evicted,
}

impl Entry {
    pub(super) fn due(&self, now: u64) -> bool {
        self.expires_at.is_some_and(|d| now >= d.get())
    }

    fn lifetime(&self, now: u64) -> Lifetime {
        match self.expires_at {
            None => Lifetime::Persistent,
            Some(d) => Lifetime::Volatile {
                deadline_ms: d.get(),
                remaining_ms: d.get() - now,
            },
        }
    }
}

impl Store {
    pub(crate) fn has_deadlines(&self) -> bool {
        self.deadlines.len != 0
    }

    /// A scheduled cycle samples the clock once. Only due entries count
    /// against the budget. A clock error leaves the index and records intact.
    pub(crate) fn expire_due(&mut self, budget: usize) -> Result<usize, TimeError> {
        if budget == 0 || !self.has_deadlines() {
            return Ok(0);
        }
        let now = match self.clock.now() {
            Ok(now) => now,
            Err(error) => {
                self.accounting.expiration_clock_errors =
                    self.accounting.expiration_clock_errors.saturating_add(1);
                return Err(error);
            }
        };
        self.accounting.expiration_cycles = self.accounting.expiration_cycles.saturating_add(1);
        Ok(self.expire_due_at(now, budget, Removal::Active))
    }

    pub(super) fn expire_due_at(&mut self, now: u64, budget: usize, cause: Removal) -> usize {
        let mut removed = 0;
        while removed < budget && self.effects.as_ref().is_none_or(Batch::can_add_removal) {
            let Some((deadline, key)) = self.deadlines.pop_due(now) else {
                break;
            };
            let (stored, entry) = self
                .entries
                .remove_entry(key.as_slice())
                .expect("indexed key is missing");
            assert_eq!(entry.expires_at, Some(deadline));
            self.access.remove(entry.node);
            if let Some(batch) = &mut self.effects {
                batch.push(Effect::Delete(&stored));
            }
            self.accounting.removed(&stored, &entry, cause);
            removed += 1;
        }
        removed
    }

    // Every keyed operation samples at most once. With no deadlines there is
    // nothing to check. An invalid wall clock defers cleanup on infallible
    // value operations rather than substituting a destructive timestamp.
    pub(super) fn operation_time(&self) -> Option<u64> {
        if !self.has_deadlines() {
            return None;
        }
        self.clock.now().ok()
    }

    pub(super) fn expire_if_needed(&mut self, key: &[u8], now: Option<u64>) {
        if let Some(t) = now
            && self.entries.get(key).is_some_and(|entry| entry.due(t))
        {
            self.reclaim(key, Removal::Lazy);
        }
    }

    fn reclaim(&mut self, key: &[u8], cause: Removal) -> bool {
        if let Some((stored, entry)) = self.remove_indexed_entry(key) {
            self.accounting.removed(&stored, &entry, cause);
            true
        } else {
            false
        }
    }

    #[cfg(test)]
    pub(crate) fn manual_clock(
        &mut self,
        initial: u64,
        step: u64,
    ) -> std::sync::Arc<std::sync::atomic::AtomicU64> {
        let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(initial));
        self.clock = Clock::Manual {
            now: now.clone(),
            step,
        };
        now
    }
}

impl Store {
    pub(crate) fn set_with_options(
        &mut self,
        key: Vec<u8>,
        value: Value,
        condition: SetCondition,
        expiry: SetExpiry,
    ) -> Result<bool, SetError> {
        let (now, proposed) = match expiry {
            SetExpiry::After(ms) | SetExpiry::At(ms) => {
                if ms <= 0 {
                    return Err(TimeError::DeadlineOutOfRange.into());
                }
                let now = self.clock.now()?;
                let deadline = if matches!(expiry, SetExpiry::After(_)) {
                    relative_deadline(now, ms)?
                } else {
                    ms
                };
                (Some(now), NonZeroU64::new(deadline as u64))
            }
            SetExpiry::Clear | SetExpiry::Keep => {
                let has_deadline = self.has_deadlines()
                    && self
                        .entries
                        .get(key.as_slice())
                        .is_some_and(|e| e.expires_at.is_some());
                let now = if has_deadline {
                    Some(self.clock.now()?)
                } else if self.memory.limit != 0 {
                    self.operation_time()
                } else {
                    None
                };
                (now, None)
            }
        };

        self.expire_if_needed(&key, now);
        let current = self.entries.get(key.as_slice());
        if (matches!(condition, SetCondition::IfMissing) && current.is_some())
            || (matches!(condition, SetCondition::IfPresent) && current.is_none())
        {
            self.accounting.rejected();
            if let Some(entry) = current {
                self.access.touch(entry.node);
            }
            return Ok(false);
        }

        if proposed
            .zip(now)
            .is_some_and(|(deadline, now)| deadline.get() <= now)
        {
            // An accepted past timestamp is an applied write and an immediate
            // expiration. The replacement never needs a slot or buffer account.
            if !self.reclaim(&key, Removal::Immediate) {
                self.accounting.record_expiration();
            }
            self.accounting.wrote();
            return Ok(true);
        }

        let expires_at = if matches!(expiry, SetExpiry::Keep) {
            current.and_then(|entry| entry.expires_at)
        } else {
            proposed
        };
        self.check_value_memory(&key, value.len(), now)
            .map_err(SetError::Memory)?;
        write_entry(
            self.entries.entry(key),
            value,
            expires_at,
            &mut self.accounting,
            &mut self.deadlines,
            &mut self.access,
            &mut self.effects,
        );
        self.accounting.observe_peak();
        Ok(true)
    }

    pub(crate) fn lifetime(&mut self, key: &[u8]) -> Result<Lifetime, TimeError> {
        let now = self.clock.now()?;
        self.expire_if_needed(key, Some(now));
        Ok(self
            .entries
            .get(key)
            .map_or(Lifetime::Missing, |e| e.lifetime(now)))
    }

    pub(crate) fn expire_after(
        &mut self,
        key: &[u8],
        milliseconds: i64,
        condition: ExpireCondition,
    ) -> Result<bool, TimeError> {
        let now = self.clock.now()?;
        let deadline = relative_deadline(now, milliseconds)?;
        // A due proposal compares below every live deadline. A missing
        // current deadline is handled separately as an infinite lifetime.
        let proposed = if milliseconds > 0 {
            NonZeroU64::new(deadline as u64)
        } else {
            None
        };

        self.expire_if_needed(key, Some(now));
        let Some(entry) = self.entries.get_mut(key) else {
            return Ok(false);
        };
        self.access.touch(entry.node);
        if !condition.accepts(entry.expires_at, proposed) {
            return Ok(false);
        }
        if proposed.is_none() {
            self.reclaim(key, Removal::Immediate);
        } else {
            update_deadline(
                entry,
                key,
                &mut self.deadlines,
                &mut self.accounting,
                proposed,
                &mut self.effects,
            );
        }
        Ok(true)
    }

    pub(crate) fn persist(&mut self, key: &[u8]) -> Result<bool, TimeError> {
        let now = self.clock.now()?;
        self.expire_if_needed(key, Some(now));
        let Some(entry) = self.entries.get_mut(key) else {
            return Ok(false);
        };
        self.access.touch(entry.node);
        if entry.expires_at.is_none() {
            return Ok(false);
        }
        update_deadline(
            entry,
            key,
            &mut self.deadlines,
            &mut self.accounting,
            None,
            &mut self.effects,
        );
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn set_expiry(&mut self, key: &[u8], expiry: Expiry) -> Result<Lifetime, TimeError> {
        let now = self.clock.now()?;
        let deadline = match expiry {
            Expiry::At(t) => Some(t),
            Expiry::After(delta) => Some(now.checked_add(delta).ok_or(TimeError::Overflow)?),
            Expiry::Remove => None,
        };
        self.expire_if_needed(key, Some(now));
        let Some(entry) = self.entries.get_mut(key) else {
            return Ok(Lifetime::Missing);
        };
        if deadline.is_some_and(|d| d <= now) {
            self.reclaim(key, Removal::Immediate);
            return Ok(Lifetime::Missing);
        }
        // Zero is already due at every valid Unix timestamp.
        let next = deadline.and_then(NonZeroU64::new);
        update_deadline(
            entry,
            key,
            &mut self.deadlines,
            &mut self.accounting,
            next,
            &mut self.effects,
        );
        Ok(entry.lifetime(now))
    }
}

impl Store {
    pub(crate) fn begin_effects(&mut self) {
        assert!(self.effects.is_none());
        self.effects = Some(Batch::default());
    }

    pub(crate) fn end_effects(&mut self) -> Batch {
        self.effects.take().expect("mutation recording in progress")
    }

    pub(crate) fn replay_effects(&mut self, effects: Vec<Effect<'_>>) -> std::io::Result<()> {
        assert!(self.effects.is_none());
        for effect in effects {
            match effect {
                Effect::Put(key, value, deadline) => self.replay_put(key, value, deadline)?,
                Effect::Delete(key) => {
                    self.reclaim(key, Removal::Explicit);
                }
                Effect::Deadline(key, deadline) => {
                    let entry = self.entries.get_mut(key).ok_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            "deadline for missing AOF key",
                        )
                    })?;
                    update_deadline(
                        entry,
                        key,
                        &mut self.deadlines,
                        &mut self.accounting,
                        deadline,
                        &mut self.effects,
                    );
                }
            }
        }
        Ok(())
    }

    pub(crate) fn replay_snapshot_effects(
        &mut self,
        effects: Vec<Effect<'_>>,
    ) -> std::io::Result<()> {
        for effect in effects {
            let Effect::Put(key, value, deadline) = effect else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "snapshot expects Put effects",
                ));
            };
            if self.entries.contains_key(key) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "duplicate snapshot key",
                ));
            }
            self.replay_put(key, value, deadline)?;
        }
        Ok(())
    }

    fn replay_put(
        &mut self,
        key: &[u8],
        value: &[u8],
        deadline: Option<NonZeroU64>,
    ) -> std::io::Result<()> {
        let copy = |bytes: &[u8]| {
            let mut owned = Vec::new();
            owned
                .try_reserve_exact(bytes.len())
                .map_err(std::io::Error::other)?;
            owned.extend_from_slice(bytes);
            Ok::<_, std::io::Error>(owned)
        };
        let key = copy(key)?;
        let value = copy(value)?;
        if self.entries.len() == self.entries.capacity() && !self.entries.contains_key(&key) {
            self.entries.try_reserve(1).map_err(std::io::Error::other)?;
        }
        write_entry(
            self.entries.entry(key),
            Value::String(value),
            deadline,
            &mut self.accounting,
            &mut self.deadlines,
            &mut self.access,
            &mut self.effects,
        );
        Ok(())
    }

    pub(crate) fn live_entries(
        &self,
        now: Option<u64>,
    ) -> impl Iterator<Item = (&[u8], &[u8], Option<NonZeroU64>)> {
        self.entries.iter().filter_map(move |(key, entry)| {
            if now.is_some_and(|time| entry.due(time)) {
                return None;
            }
            let Value::String(value) = &entry.value;
            Some((key.as_slice(), value.as_slice(), entry.expires_at))
        })
    }

    // The published image already omits these keys. Drop the same entries
    // from memory before allowing a command to log a new effect.
    pub(crate) fn discard_image_expirations(&mut self, now: Option<u64>) {
        debug_assert!(self.effects.is_none());
        if let Some(time) = now {
            self.expire_due_at(time, usize::MAX, Removal::Active);
        }
    }

    pub(crate) fn recovery_time(&self) -> Result<Option<u64>, TimeError> {
        self.has_deadlines().then(|| self.clock.now()).transpose()
    }

    pub(crate) fn recovery_expiration_batch(&mut self, now: u64) -> (usize, Batch) {
        self.begin_effects();
        let removed = self.expire_due_at(now, usize::MAX, Removal::Active);
        (removed, self.end_effects())
    }

    pub(crate) fn reset_recovery_events(&mut self) {
        self.accounting.reset_recovery_events();
    }
}

#[cfg(test)]
mod active_tests;
#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests;
