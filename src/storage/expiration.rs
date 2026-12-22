//! Absolute Unix milliseconds. Operational timeouts still use Instant.
use super::{Entry, Store};
use std::num::NonZeroU64;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeError {
    BeforeEpoch,
    Overflow,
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

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Expiry {
    At(u64),
    After(u64),
    Remove,
}

pub(super) enum Removal {
    Explicit,
    Immediate,
    Lazy,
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
    // Every keyed operation samples at most once. With no deadlines there is
    // nothing to check. An invalid wall clock defers cleanup on infallible
    // value operations rather than substituting a destructive timestamp.
    pub(super) fn operation_time(&self) -> Option<u64> {
        if self.accounting.volatile == 0 {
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

    fn reclaim(&mut self, key: &[u8], cause: Removal) {
        if let Some((stored, entry)) = self.entries.remove_entry(key) {
            self.accounting.removed(&stored, &entry, cause);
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

// The internal metadata interface has no public command callers in Phase 7A.
#[cfg_attr(not(test), allow(dead_code))]
impl Store {
    pub(crate) fn lifetime(&mut self, key: &[u8]) -> Result<Lifetime, TimeError> {
        let now = self.clock.now()?;
        self.expire_if_needed(key, Some(now));
        Ok(self
            .entries
            .get(key)
            .map_or(Lifetime::Missing, |e| e.lifetime(now)))
    }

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
        self.accounting.volatile -= usize::from(entry.expires_at.is_some());
        entry.expires_at = next;
        self.accounting.volatile += usize::from(next.is_some());
        Ok(entry.lifetime(now))
    }
}

#[cfg(test)]
mod properties;
#[cfg(test)]
mod tests;
