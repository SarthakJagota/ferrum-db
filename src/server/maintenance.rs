//! Schedule bounded maintenance using monotonic time. Store supplies wall time.

use super::{SharedState, ShutdownHandle, lock_state};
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

pub(super) fn start(
    state: SharedState,
    handle: ShutdownHandle,
    pending: Arc<AtomicBool>,
    mut schedule: Schedule,
) -> io::Result<JoinHandle<io::Result<()>>> {
    thread::Builder::new()
        .name("ferrumdb-expiry".into())
        .spawn(move || {
            while !handle.wait_for_shutdown(schedule.remaining()) {
                if pending.load(Relaxed) {
                    let mut database = lock_state(&state)?;
                    if handle.draining() {
                        break;
                    }
                    database.expire_due(schedule.batch_size);
                }
                // Missed intervals never trigger back-to-back catch-up work.
                schedule.restart();
            }
            Ok(())
        })
}
