//! Optional command synchronization diagnostics. One fixed-size summary per socket, emitted on exit.
use crate::protocol::Frame;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::io::Write;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

pub(super) fn command(request: &Frame) -> &'static str {
    let Frame::Array(parts) = request else {
        return "OTHER";
    };
    if let Some(Frame::BulkString(name)) = parts.first() {
        for known in ["GET", "INCR", "PING"] {
            if name.eq_ignore_ascii_case(known.as_bytes()) {
                return known;
            }
        }
    }
    "OTHER"
}

const LIMIT: usize = 128;
const CUTS: [u64; 6] = [100, 1000, 5000, 10000, 50000, 100000];
type Event = (u64, u64, u64, u64, u64, &'static str);
struct Tail {
    origin: Instant,
    threshold: u64,
    above: [u64; 6],
    eligible: u64,
    events: BinaryHeap<Reverse<Event>>,
}

impl Tail {
    fn new(threshold: u64) -> Self {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        Self {
            origin: *ORIGIN.get_or_init(Instant::now),
            threshold,
            above: [0; 6],
            eligible: 0,
            events: BinaryHeap::with_capacity(LIMIT),
        }
    }
    fn add(&mut self, seq: u64, command: &'static str, requested: Instant, wait: u64, hold: u64) {
        for (count, us) in self.above.iter_mut().zip(CUTS) {
            *count += u64::from(wait > us * 1000);
        }
        // Keep the largest waits OR holds, including late events after the cap.
        let cost = wait.max(hold);
        if cost <= self.threshold {
            return;
        }
        self.eligible += 1;
        let event = Reverse((
            cost,
            seq,
            requested.duration_since(self.origin).as_nanos() as u64,
            wait,
            hold,
            command,
        ));
        if self.events.len() < LIMIT {
            self.events.push(event)
        } else if let Some(mut least) = self.events.peek_mut() {
            *least = (*least).min(event);
        }
    }
}

#[derive(Default)]
struct Distribution {
    total: u128,
    max: u128,
    bins: [u64; 32],
}

impl Distribution {
    fn add(&mut self, time: Duration) {
        let ns = time.as_nanos();
        self.total += ns;
        self.max = self.max.max(ns);
        // Upper edges 1, 2, 4, ... ns. Bin 31 is overflow.
        let bin = ns.saturating_sub(1).checked_ilog2().map_or(0, |i| i + 1);
        self.bins[bin.min(31) as usize] += 1;
    }
}

pub(super) struct Timings {
    port: u16,
    skip: u64,
    count: u64,
    wait: Distribution,
    hold: Distribution,
    tail: Option<Tail>,
}

impl Timings {
    pub(super) fn new(port: u16) -> Self {
        Self {
            port,
            skip: std::env::var("FERRUMDB_LOCK_SKIP")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            count: 0,
            wait: Distribution::default(),
            hold: Distribution::default(),
            tail: std::env::var("FERRUMDB_TAIL_US")
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .map(|us| Tail::new(us.saturating_mul(1000))),
        }
    }

    pub(super) fn record(
        &mut self,
        command: &'static str,
        requested: Instant,
        wait: Duration,
        hold: Duration,
    ) {
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        self.count += 1;
        self.wait.add(wait);
        self.hold.add(hold);
        if let Some(tail) = self.tail.as_mut() {
            tail.add(
                self.count,
                command,
                requested,
                wait.as_nanos() as u64,
                hold.as_nanos() as u64,
            );
        }
    }
}

impl Drop for Timings {
    fn drop(&mut self) {
        if let Some(tail) = &self.tail {
            let mut log = std::io::stderr().lock();
            let _ = writeln!(
                log,
                "TAIL [{},{},{:?}]",
                self.port, tail.eligible, tail.above
            );
            for Reverse((_, seq, at, wait, hold, cmd)) in &tail.events {
                let _ = writeln!(
                    log,
                    "EVENT [{},{},{},{},{},\"{}\"]",
                    self.port, seq, at, wait, hold, cmd
                );
            }
        }
        if self.count == 0 {
            return;
        }
        let w = &self.wait;
        let h = &self.hold;
        let _ = writeln!(
            std::io::stderr().lock(),
            "LOCK [{},{},{},{},{},{},{:?},{:?}]",
            self.port,
            self.count,
            w.total,
            w.max,
            h.total,
            h.max,
            w.bins,
            h.bins
        );
    }
}

pub(super) struct WorkerTimings {
    pub(super) locks: Timings,
    pub(super) queue: QueueTimings,
}

impl WorkerTimings {
    pub(super) fn new(port: u16) -> Self {
        let locks = Timings::new(port);
        let queue = QueueTimings {
            port,
            skip: locks.skip,
            ..Default::default()
        };
        Self { locks, queue }
    }
}

#[derive(Default)]
pub(super) struct QueueTimings {
    port: u16,
    skip: u64,
    count: u64,
    full: u64,
    totals: [u128; 5],
    peaks: [u128; 5],
}

impl QueueTimings {
    pub(super) fn record(
        &mut self,
        start: Instant,
        submitted: Instant,
        began: Instant,
        ended: Instant,
        full: bool,
    ) {
        let received = Instant::now();
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        self.count += 1;
        self.full += u64::from(full);
        // send() can return after dequeue. Only charge observable residence.
        let times = [
            submitted - start,
            began.saturating_duration_since(submitted),
            ended - began,
            received - ended,
            received - start,
        ];
        for (i, time) in times.into_iter().enumerate() {
            let ns = time.as_nanos();
            self.totals[i] += ns;
            self.peaks[i] = self.peaks[i].max(ns);
        }
    }
}

impl Drop for QueueTimings {
    fn drop(&mut self) {
        if self.count != 0 {
            let _ = writeln!(
                std::io::stderr().lock(),
                "QUEUE [{},{},{},{:?},{:?}]",
                self.port,
                self.count,
                self.full,
                self.totals,
                self.peaks
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queue_timings_skip_warmup_and_bound_overlapping_intervals() {
        let mut t = QueueTimings {
            skip: 1,
            ..Default::default()
        };
        let now = Instant::now();
        let at = |n| now + Duration::from_nanos(n);
        t.record(now, now, now, now, true);
        t.record(now, at(5), at(3), at(4), true);
        t.record(now, at(1), at(7), at(9), false);
        assert_eq!((t.count, t.full), (2, 1));
        assert_eq!(&t.totals[..3], &[6, 6, 3]);
        assert_eq!(&t.peaks[..3], &[5, 6, 2]);
    }

    #[test]
    fn largest_late_stall_survives_bounded_retention() {
        let mut tail = Tail::new(100000);
        for i in 0..200 {
            tail.add(i, "GET", tail.origin, 100000 + i, 1);
        }
        tail.add(201, "GET", tail.origin, 0, 999999);
        assert_eq!(tail.events.len(), LIMIT);
        assert_eq!(tail.eligible, 200);
        assert_eq!(tail.above, [199, 0, 0, 0, 0, 0]);
        assert!(tail.events.iter().any(|Reverse(e)| e.1 == 201));
        assert!(tail.events.iter().all(|Reverse(e)| e.1 > 1));
    }

    #[test]
    fn command_metadata_is_an_allow_list() {
        let input = |s: &[u8]| Frame::Array(vec![Frame::BulkString(s.to_vec())]);
        assert_eq!(command(&input(b"gEt")), "GET");
        assert_eq!(command(&input(b"private data")), "OTHER");
    }
    #[test]
    fn excludes_prefix_and_accumulates_both_distributions() {
        let mut t = Timings::new(0);
        t.skip = 1;
        for n in [100, 0, 1, 2, 3, 4] {
            t.record(
                "GET",
                Instant::now(),
                Duration::from_nanos(n),
                Duration::from_nanos(2 * n),
            );
        }
        assert_eq!(
            (t.count, t.wait.total, t.wait.max, t.hold.total, t.hold.max),
            (5, 10, 4, 20, 8)
        );
        assert_eq!(t.wait.bins[..3], [2, 1, 2]);
        assert_eq!(t.hold.bins[..4], [1, 1, 1, 2]);
    }
}
