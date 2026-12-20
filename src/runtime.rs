//! One server's lifetime and events. Storage owns its own mutation counters.

use std::time::Instant;

pub(crate) struct Runtime {
    started: Instant,
    pub(crate) tcp_port: Option<u16>,
    pub(crate) connections: u64,
    pub(crate) processed: u64,
    pub(crate) succeeded: u64,
    pub(crate) command_errors: u64,
    pub(crate) protocol_errors: u64,
}

impl Runtime {
    pub(crate) fn new() -> Self {
        Self {
            started: Instant::now(),
            tcp_port: None,
            connections: 0,
            processed: 0,
            succeeded: 0,
            command_errors: 0,
            protocol_errors: 0,
        }
    }

    pub(crate) fn uptime(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.started).as_secs()
    }

    pub(crate) fn accepted(&mut self, port: Option<u16>) {
        self.tcp_port = port;
        self.connections = self.connections.saturating_add(1);
    }

    pub(crate) fn completed(&mut self, failed: bool) {
        self.processed = self.processed.saturating_add(1);
        let outcome = if failed {
            &mut self.command_errors
        } else {
            &mut self.succeeded
        };
        *outcome = outcome.saturating_add(1);
    }

    pub(crate) fn protocol_error(&mut self) {
        self.protocol_errors = self.protocol_errors.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn uptime_uses_elapsed_whole_seconds_without_sleeping() {
        let runtime = Runtime::new();
        let start = runtime.started;
        assert_eq!(runtime.uptime(start), 0);
        assert_eq!(runtime.uptime(start + Duration::from_millis(999)), 0);
        assert_eq!(runtime.uptime(start + Duration::from_secs(1)), 1);
        assert_eq!(runtime.uptime(start + Duration::from_secs(86_401)), 86_401);
    }

    #[test]
    fn event_counters_saturate_independently() {
        let mut runtime = Runtime::new();
        runtime.connections = u64::MAX;
        runtime.processed = u64::MAX;
        runtime.succeeded = u64::MAX;
        runtime.command_errors = u64::MAX;
        runtime.protocol_errors = u64::MAX;
        runtime.accepted(Some(1234));
        runtime.completed(true);
        runtime.completed(false);
        runtime.protocol_error();
        assert_eq!(runtime.connections, u64::MAX);
        assert_eq!(runtime.processed, u64::MAX);
        assert_eq!(runtime.succeeded, u64::MAX);
        assert_eq!(runtime.command_errors, u64::MAX);
        assert_eq!(runtime.protocol_errors, u64::MAX);
    }
}
