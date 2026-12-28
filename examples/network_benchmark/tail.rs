//! Fixed-duration diagnostic mode. The Phase 6B fixed-operation path stays separate.
use super::*;
use std::fs::File;
use std::io::BufWriter;

const SECOND: u64 = 1_000_000_000;
const CUTS_US: [u64; 9] = [100, 500, 1000, 5000, 10000, 50000, 100000, 250000, 500000];
const LIMIT: usize = 8_000_000;

#[derive(Clone, Copy)]
struct Sample {
    due: u64,
    sent: u64,
    done: u64,
}

struct Worker {
    port: u16,
    samples: Vec<Sample>,
    failed: usize,
}

fn ns(d: Duration) -> u64 {
    d.as_nanos() as u64
}

fn quantile(values: &[u64], basis: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    values[(values.len() * basis).div_ceil(10000) - 1]
}

fn above(values: &[u64]) -> [usize; 9] {
    CUTS_US.map(|us| values.len() - values.partition_point(|&n| n <= us * 1000))
}

fn mean(values: &[u64]) -> f64 {
    values.iter().sum::<u64>() as f64 / values.len().max(1) as f64
}

// Return the latest due global slot on this worker's round-robin lane.
// Older unserved arrivals expire rather than forming a catch-up burst.
fn latest(now: u64, rate: u64, next: u64, stride: u64) -> Option<u64> {
    let due = ((now + 1) * rate - 1) / SECOND;
    (due >= next).then(|| next + (due - next) / stride * stride)
}

fn drive(
    c: &Config,
    id: usize,
    ops: &[Op],
    client: &mut Client,
    start: Instant,
    order: &[usize],
    samples: &mut Vec<Sample>,
) -> io::Result<usize> {
    let window = c.duration_ms * 1_000_000;
    let mut stats = Stats::default();
    let mut next = id as u64;
    let stride = c.clients as u64;
    loop {
        let sent = ns(start.elapsed());
        if sent >= window {
            break;
        }
        let due = if c.rate == 0 {
            sent
        } else {
            let Some(slot) = latest(sent, c.rate, next, stride) else {
                thread::yield_now();
                continue;
            };
            next = slot + stride;
            slot * SECOND / c.rate
        };
        if samples.len() == LIMIT / c.clients {
            return Err(Error::other("sample budget exceeded, shorten run"));
        }
        let first = samples.len() * c.depth;
        let indices = (first..first + c.depth).map(|i| order[i % order.len()]);
        if c.depth == 1 {
            client
                .input
                .get_mut()
                .write_all(&ops[order[first % order.len()]].wire)?;
        } else {
            client.output.clear();
            for index in indices.clone() {
                client.output.extend_from_slice(&ops[index].wire);
            }
            client.input.get_mut().write_all(&client.output)?;
        }
        for index in indices {
            stats.observe(c, index, &ops[index], client.read()?);
        }
        let done = ns(start.elapsed());
        samples.push(Sample { due, sent, done });
    }
    if let Some(error) = stats.first_error {
        eprintln!("{error}");
    }
    Ok(stats.failed)
}

fn measure(c: &Config, ops: &[Op], prefix: &str, control: &mut Client) -> io::Result<Vec<Worker>> {
    thread::scope(|scope| {
        let (ready, rx) = mpsc::channel();
        let mut handles = Vec::new();
        let mut gates = Vec::new();
        for id in 0..c.clients {
            let ready = ready.clone();
            let (go, gate) = mpsc::channel::<Instant>();
            gates.push(go);
            handles.push(scope.spawn(move || -> io::Result<Worker> {
                let mut client = Client::connect(c.address)?;
                let port = client.input.get_ref().local_addr()?.port();
                let order = plan(c, id, 65536, false);
                let mut samples = Vec::with_capacity((2_000_000 / c.clients).min(500_000));
                let mut warm = Stats::default();
                exercise(&mut client, c, ops, &plan(c, id, c.warmup, true), &mut warm)?;
                if let Some(err) = warm.first_error {
                    return Err(Error::other(err));
                }
                ready.send(()).map_err(Error::other)?;
                drop(ready);
                let start = gate
                    .recv_timeout(Duration::from_secs(30))
                    .map_err(Error::other)?;
                thread::sleep(start.saturating_duration_since(Instant::now()));
                let failed = drive(c, id, ops, &mut client, start, &order, &mut samples)?;
                client.finish()?;
                Ok(Worker {
                    port,
                    samples,
                    failed,
                })
            }));
        }
        drop(ready);
        for _ in 0..c.clients {
            if rx.recv_timeout(Duration::from_secs(30)).is_err() {
                drop(gates);
                for h in handles {
                    if let Ok(Err(err)) = h.join() {
                        return Err(err);
                    }
                }
                return Err(Error::other("preparation failed"));
            }
        }
        counters(control, c, prefix, true)?;
        println!("READY");
        io::stdout().flush()?;
        let start = Instant::now() + Duration::from_millis(100);
        for sender in gates {
            sender.send(start).map_err(Error::other)?;
        }
        handles
            .into_iter()
            .map(|h| h.join().map_err(|_| Error::other("worker panicked"))?)
            .collect()
    })
}

fn gap(samples: &[Sample], window: u64) -> u64 {
    let mut last = 0;
    let mut longest = 0;
    for s in samples {
        longest = longest.max(s.done - last);
        last = s.done;
    }
    longest.max(window.saturating_sub(last))
}

fn distribution(label: &str, values: &mut [u64]) {
    values.sort_unstable();
    let avg = mean(values);
    let sd = (values
        .iter()
        .map(|&n| (n as f64 - avg).powi(2))
        .sum::<f64>()
        / values.len().max(1) as f64)
        .sqrt();
    let q = |b| quantile(values, b);
    println!(
        "{label} [{},{avg},{sd},{},{},{},{},{},{},{},{:?}]",
        values.first().copied().unwrap_or(0),
        q(5000),
        q(9000),
        q(9500),
        q(9900),
        q(9990),
        q(9999),
        q(10000),
        above(values)
    );
}

pub(super) fn run(c: &Config, ops: &[Op], prefix: &str, control: &mut Client) -> io::Result<()> {
    let workers = measure(c, ops, prefix, control)?;
    let count: usize = workers.iter().map(|w| w.samples.len()).sum();
    let failed: usize = workers.iter().map(|w| w.failed).sum();
    let window = c.duration_ms * 1_000_000;
    let elapsed = workers
        .iter()
        .filter_map(|w| w.samples.last().map(|s| s.done))
        .max()
        .unwrap_or(0)
        .max(window);
    let mut raw = std::env::var_os("FERRUMDB_SAMPLE_FILE")
        .map(File::create_new)
        .transpose()?
        .map(BufWriter::new);
    let mut combined = Vec::with_capacity(count);
    let mut draining = 0;
    for (id, w) in workers.iter().enumerate() {
        let mut latencies = Vec::with_capacity(w.samples.len());
        for s in &w.samples {
            if let Some(file) = raw.as_mut() {
                for x in [s.due, s.sent, s.done] {
                    file.write_all(&x.to_le_bytes())?;
                }
            }
            draining += usize::from(s.done > window);
            latencies.push(s.done - s.sent);
        }
        combined.extend_from_slice(&latencies);
        latencies.sort_unstable();
        println!(
            "WORKER [{id},{},{},{},{},{},{},{},{}]",
            w.port,
            w.samples.len(),
            w.failed,
            mean(&latencies),
            quantile(&latencies, 9900),
            quantile(&latencies, 10000),
            gap(&w.samples, window),
            w.samples.first().map_or(window, |s| s.sent)
        );
    }
    if let Some(file) = raw.as_mut() {
        file.flush()?;
    }
    println!("RUN [{elapsed},{count},{failed},{draining}]");
    distribution("LATENCY", &mut combined);
    if c.rate != 0 {
        for label in ["DISPATCH", "ARRIVAL"] {
            combined.clear();
            for s in workers.iter().flat_map(|w| &w.samples) {
                combined.push(if label == "DISPATCH" {
                    s.sent - s.due
                } else {
                    s.done - s.due
                });
            }
            distribution(label, &mut combined);
        }
    }
    if count == 0 || failed != 0 {
        return Err(Error::other("empty or failed duration workload"));
    }
    if c.counter() {
        for (id, worker) in workers.iter().enumerate().take(c.slots()) {
            let expected = if c.workload == "shared" {
                count * c.depth
            } else {
                worker.samples.len() * c.depth
            };
            if control.call(vec![b"GET".to_vec(), key(prefix, id)])?
                != Frame::BulkString(expected.to_string().into_bytes())
            {
                return Err(Error::other("incorrect final counter"));
            }
        }
    }
    control.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extreme_ranks_use_all_observations() {
        let sorted = (1..=10000).collect::<Vec<_>>();
        assert_eq!(quantile(&sorted, 9000), 9000);
        assert_eq!(quantile(&sorted, 9990), 9990);
        assert_eq!(quantile(&sorted, 9999), 9999);
        assert_eq!(quantile(&[1, 1, 4], 9999), 4);
        assert_eq!(quantile(&[], 9999), 0);
        assert_eq!(mean(&[]), 0.0);
    }

    #[test]
    fn exceedances_are_strict_and_nested() {
        let samples = [100000, 100001, 500000, 500001, 500000001];
        assert_eq!(above(&samples), [4, 2, 1, 1, 1, 1, 1, 1, 1]);
        assert_eq!(above(&[]), [0; 9]);
    }

    #[test]
    fn progress_gaps_include_launch_idle_tail_and_drain() {
        let sample = |done| Sample {
            due: 0,
            sent: 0,
            done,
        };
        assert_eq!(gap(&[], 100), 100);
        assert_eq!(gap(&[sample(70), sample(85)], 100), 70);
        assert_eq!(gap(&[sample(10), sample(20)], 100), 80);
        assert_eq!(gap(&[sample(5), sample(105)], 100), 100);
    }

    #[test]
    fn arrivals_are_absolute_and_expired_slots_do_not_replay() {
        assert_eq!(latest(0, 100_000, 1, 8), None);
        assert_eq!(latest(10000, 100_000, 1, 8), Some(1));
        assert_eq!(latest(169999, 100_000, 1, 8), Some(9));
        assert_eq!(latest(170000, 100_000, 1, 8), Some(17));
        assert_eq!(latest(170000, 100_000, 25, 8), None);
    }

    #[test]
    fn duration_matrix_accepts_writes_and_batched_reads_and_increments() {
        for args in [
            "--duration-ms 10 --workload set",
            "--duration-ms 10 --workload read-heavy --clients 64",
            "--duration-ms 10 --workload get --depth 64",
            "--duration-ms 10 --workload shared --depth 16",
            "--duration-ms 10 --workload set --depth 16 --ttl-ms 600000",
        ] {
            assert!(
                Config::parse(args.split_whitespace().map(String::from)).is_ok(),
                "{args}"
            );
        }
    }

    #[test]
    fn invalid_duration_combinations_are_rejected() {
        for args in [
            "--duration-ms 0",
            "--duration-ms 30001",
            "--duration-ms 10 --operations 50",
            "--rate 25000",
            "--duration-ms 5 --depth 2",
            "--duration-ms 10 --workload read-heavy --depth 2",
            "--duration-ms 10 --workload shared --ttl-ms 600000",
            "--duration-ms 10 --workload set --ttl-ms 100",
            "--duration-ms 10 --workload get --depth 4 --rate 100",
            "--duration-ms 10 --rate 200001 --workload get",
        ] {
            assert!(
                Config::parse(args.split_whitespace().map(String::from)).is_err(),
                "{args}"
            );
        }
    }
}
