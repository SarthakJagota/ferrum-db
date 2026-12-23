//! Schedule bounded maintenance using monotonic time. Store supplies wall time.

use super::{ServerState, SharedState, ShutdownHandle, lock_state};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(super) struct Schedule {
    interval: Duration,
    last_cycle: Instant,
    pub(super) batch_size: usize,
}

impl Schedule {
    pub(super) fn new(interval: Duration, batch_size: usize) -> Option<Self> {
        (!interval.is_zero()).then(|| Self {
            interval,
            last_cycle: Instant::now(),
            batch_size,
        })
    }

    pub(super) fn remaining(&self) -> Duration {
        self.interval.saturating_sub(self.last_cycle.elapsed())
    }

    pub(super) fn restart(&mut self) {
        self.last_cycle = Instant::now();
    }
}

const SYNC_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct Schedules {
    expiry: Option<Schedule>,
    next_sync: Option<Instant>,
}

impl Schedules {
    pub(super) fn new(expiry: Option<Schedule>, everysec: bool) -> Self {
        Self {
            expiry,
            next_sync: everysec.then(|| Instant::now() + SYNC_INTERVAL),
        }
    }

    pub(super) fn remaining(&self) -> Option<Duration> {
        self.expiry
            .as_ref()
            .map(Schedule::remaining)
            .into_iter()
            .chain(
                self.next_sync
                    .map(|at| at.saturating_duration_since(Instant::now())),
            )
            .min()
    }

    fn sync_due(&self, now: Instant) -> bool {
        self.next_sync.is_some_and(|at| now >= at)
    }

    pub(super) fn run(&mut self, state: &mut ServerState) {
        if let Some(expiry) = &mut self.expiry
            && expiry.remaining().is_zero()
        {
            state.expire_due(expiry.batch_size);
            expiry.restart();
        }
        if self.sync_due(Instant::now()) && !state.runtime.lifecycle.draining() {
            state.periodic_sync();
            self.next_sync = Some(Instant::now() + SYNC_INTERVAL);
        }
    }
}

pub(super) fn start(
    state: SharedState,
    handle: ShutdownHandle,
    pending: Option<Arc<AtomicBool>>,
    mut schedules: Schedules,
) -> io::Result<JoinHandle<io::Result<()>>> {
    thread::Builder::new()
        .name("ferrumdb-maintenance".into())
        .spawn(move || {
            while let Some(wait) = schedules.remaining() {
                if handle.wait_for_shutdown(wait) {
                    break;
                }
                if let Some(expiry) = &mut schedules.expiry
                    && expiry.remaining().is_zero()
                    && pending.as_ref().is_some_and(|hint| !hint.load(Relaxed))
                {
                    // Keep the idle expiration tick off the database mutex.
                    expiry.restart();
                }
                if schedules.remaining().is_some_and(|wait| wait.is_zero()) {
                    let mut database = lock_state(&state)?;
                    if handle.draining() {
                        break;
                    }
                    schedules.run(&mut database);
                }
            }
            Ok(())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periodic_sync_is_due_at_the_monotonic_deadline_independent_of_expiration() {
        let schedules = Schedules::new(None, true);
        let due = schedules.next_sync.unwrap();
        assert!(!schedules.sync_due(due - Duration::from_nanos(1)));
        assert!(schedules.sync_due(due));
        assert!(schedules.sync_due(due + Duration::from_secs(10)));
        assert!(!Schedules::new(None, false).sync_due(due));
        assert!(schedules.remaining().unwrap() <= SYNC_INTERVAL);
    }
}
