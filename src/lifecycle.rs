//! Connection accounting is independent of command execution. Never hold this
//! lock across socket operations, channel operations, or joins.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientStats {
    pub active: usize,
    pub max_clients: usize,
    pub peak: usize,
    pub accepted: u64,
    pub admitted: u64,
    pub rejected: u64,
    pub shutdown_rejections: u64,
    pub closed: u64,
    pub normal_closes: u64,
    pub idle_disconnects: u64,
    pub worker_creation_failures: u64,
    pub write_timeouts: u64,
    pub(crate) port: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    Draining(Instant),
    Stopped,
}

struct State {
    phase: Phase,
    clients: ClientStats,
}

struct Control {
    state: Mutex<State>,
    changed: Condvar,
    draining: AtomicBool,
}

#[derive(Clone)]
pub struct ShutdownHandle(Arc<Control>);

pub(crate) enum Admission {
    Full,
    Draining,
    Granted(ConnectionPermit),
}

pub(crate) enum Close {
    SpawnFailed,
    Eof,
    Idle,
    WriteTimeout,
    Other,
}

pub(crate) struct ConnectionPermit {
    handle: ShutdownHandle,
    pub(crate) reason: Close,
}

fn increment(n: &mut u64) {
    *n = n.saturating_add(1);
}

impl ShutdownHandle {
    pub(crate) fn new(max_clients: usize) -> Self {
        Self(Arc::new(Control {
            state: Mutex::new(State {
                phase: Phase::Running,
                clients: ClientStats {
                    max_clients,
                    ..Default::default()
                },
            }),
            changed: Condvar::new(),
            draining: AtomicBool::new(false),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Teardown must still release permits after unwinding. This lock
        // contains only lifecycle bookkeeping, never database state.
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn clients(&self) -> ClientStats {
        self.lock().clients
    }

    pub fn phase(&self) -> Phase {
        self.lock().phase
    }

    /// Returns true only for the caller that initiated draining.
    pub fn shutdown(&self) -> bool {
        let mut state = self.lock();
        if state.phase != Phase::Running {
            return false;
        }
        state.phase = Phase::Draining(Instant::now());
        self.0.draining.store(true, Ordering::Release);
        self.0.changed.notify_all();
        true
    }

    // An acquire read is the command admission boundary. The timestamp and
    // counters themselves are always accessed under the lifecycle mutex.
    pub(crate) fn draining(&self) -> bool {
        self.0.draining.load(Ordering::Acquire)
    }

    pub(crate) fn stopped(&self) {
        self.lock().phase = Phase::Stopped;
        self.0.changed.notify_all();
    }

    pub(crate) fn wait_for_activity(&self, timeout: Duration) {
        let state = self.lock();
        if state.phase == Phase::Running {
            drop(
                self.0
                    .changed
                    .wait_timeout(state, timeout)
                    .unwrap_or_else(|e| e.into_inner()),
            );
        }
    }

    pub(crate) fn wait_for_shutdown(&self, timeout: Duration) -> bool {
        let (state, _) = self
            .0
            .changed
            .wait_timeout_while(self.lock(), timeout, |state| state.phase == Phase::Running)
            .unwrap_or_else(|e| e.into_inner());
        state.phase != Phase::Running
    }

    pub(crate) fn admit(&self, port: Option<u16>) -> Admission {
        let mut state = self.lock();
        let State { phase, clients } = &mut *state;
        increment(&mut clients.accepted);
        clients.port = port;
        if *phase != Phase::Running {
            increment(&mut clients.shutdown_rejections);
            return Admission::Draining;
        }
        if clients.active >= clients.max_clients {
            increment(&mut clients.rejected);
            return Admission::Full;
        }
        clients.active += 1;
        clients.peak = clients.peak.max(clients.active);
        increment(&mut clients.admitted);
        Admission::Granted(ConnectionPermit {
            handle: self.clone(),
            // If Builder::spawn fails the closure is dropped before entry.
            reason: Close::SpawnFailed,
        })
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        let mut state = self.handle.lock();
        let c = &mut state.clients;
        c.active -= 1;
        increment(&mut c.closed);
        match self.reason {
            Close::SpawnFailed => increment(&mut c.worker_creation_failures),
            Close::Idle => increment(&mut c.idle_disconnects),
            Close::WriteTimeout => increment(&mut c.write_timeouts),
            Close::Eof => increment(&mut c.normal_closes),
            Close::Other => {}
        }
        self.handle.0.changed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_spawn_drops_unstarted_closure_and_unwinding_returns_the_slot() {
        let handle = ShutdownHandle::new(1);
        let Admission::Granted(permit) = handle.admit(None) else {
            panic!()
        };
        let unstarted = move || drop(permit);
        drop(unstarted);
        assert_eq!(handle.clients().worker_creation_failures, 1);
        let Admission::Granted(mut permit) = handle.admit(None) else {
            panic!()
        };
        assert!(
            std::panic::catch_unwind(move || {
                permit.reason = Close::Other;
                let _guard = permit;
                panic!("worker failed");
            })
            .is_err()
        );
        assert_eq!(handle.clients().active, 0);
        assert_eq!(handle.clients().closed, 2);
        assert_eq!(handle.clients().worker_creation_failures, 1);
    }

    #[test]
    fn shutdown_rejection_and_saturating_counters() {
        let handle = ShutdownHandle::new(1);
        handle.lock().clients.accepted = u64::MAX;
        assert!(handle.shutdown());
        assert!(matches!(handle.admit(None), Admission::Draining));
        assert_eq!(handle.clients().accepted, u64::MAX);
        assert_eq!(handle.clients().shutdown_rejections, 1);
        assert_eq!(handle.clients().rejected, 0);
    }
}
