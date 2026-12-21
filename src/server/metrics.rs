//! Command locks only. One fixed-size summary per socket, emitted on exit.
use std::io::Write;
use std::time::Duration;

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
        }
    }

    pub(super) fn record(&mut self, wait: Duration, hold: Duration) {
        if self.skip > 0 {
            self.skip -= 1;
            return;
        }
        self.count += 1;
        self.wait.add(wait);
        self.hold.add(hold);
    }
}

impl Drop for Timings {
    fn drop(&mut self) {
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn excludes_prefix_and_accumulates_both_distributions() {
        let mut t = Timings::new(0);
        t.skip = 1;
        for n in [100, 0, 1, 2, 3, 4] {
            t.record(Duration::from_nanos(n), Duration::from_nanos(2 * n));
        }
        assert_eq!(
            (t.count, t.wait.total, t.wait.max, t.hold.total, t.hold.max),
            (5, 10, 4, 20, 8)
        );
        assert_eq!(t.wait.bins[..3], [2, 1, 2]);
        assert_eq!(t.hold.bins[..4], [1, 1, 1, 2]);
    }
}
