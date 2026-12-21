//! Closed-loop RESP2 load generator. See docs/network-benchmarks.md.
#[path = "network_benchmark/tail.rs"]
mod tail;
#[path = "network_benchmark/workload.rs"]
mod workload;

#[cfg(test)]
#[path = "network_benchmark/tests.rs"]
mod tests;

use ferrumdb::protocol::{Frame, IncrementalDecoder};
use std::io::{self, BufRead, BufReader, Error, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use workload::{Config, Op, key, plan, prepare, request};

struct Client {
    input: BufReader<TcpStream>,
    output: Vec<u8>,
    decoder: IncrementalDecoder,
}

impl Client {
    fn connect(address: SocketAddr) -> io::Result<Self> {
        let timeout = Duration::from_secs(10);
        let s = TcpStream::connect_timeout(&address, timeout)?;
        s.set_nodelay(true)?;
        s.set_read_timeout(Some(timeout))?;
        s.set_write_timeout(Some(timeout))?;
        Ok(Self {
            input: BufReader::new(s),
            output: Vec::new(),
            decoder: IncrementalDecoder::new(),
        })
    }
    fn read(&mut self) -> io::Result<Frame> {
        loop {
            let buf = self.input.fill_buf()?;
            if buf.is_empty() {
                return Err(Error::other("EOF before reply"));
            }
            let (used, frame) = self.decoder.feed(buf).map_err(Error::other)?;
            self.input.consume(used);
            if let Some(value) = frame {
                return Ok(value);
            }
        }
    }
    fn call(&mut self, parts: Vec<Vec<u8>>) -> io::Result<Frame> {
        self.input.get_mut().write_all(&request(parts))?;
        self.read()
    }
    fn finish(&mut self) -> io::Result<()> {
        self.input.get_mut().shutdown(Shutdown::Write)?;
        if !self.input.fill_buf()?.is_empty() {
            return Err(Error::other("extra pipeline data"));
        }
        Ok(())
    }
}

#[derive(Default)]
struct Stats {
    samples: Vec<u64>,
    ok: usize,
    failed: usize,
    unfinished: usize,
    last: i64,
    first_error: Option<String>,
}

impl Stats {
    fn observe(&mut self, c: &Config, index: usize, op: &Op, reply: Frame) {
        let valid = if c.counter() {
            if let Frame::Integer(n) = reply {
                let valid = n > self.last && (c.workload == "shared" || n == self.last + 1);
                self.last = n;
                valid
            } else {
                false
            }
        } else {
            op.expected == reply
        };
        if valid {
            self.ok += 1
        } else {
            self.failed += 1;
            self.first_error.get_or_insert_with(|| match reply {
                Frame::Error(msg) => format!("command error at slot {index}: {msg}"),
                _ => format!("unexpected reply or ordering at slot {index}"),
            });
        }
    }
}

fn exercise(
    client: &mut Client,
    c: &Config,
    ops: &[Op],
    order: &[usize],
    stats: &mut Stats,
) -> io::Result<()> {
    for batch in order.chunks(c.depth) {
        client.output.clear();
        for &i in batch {
            client.output.extend_from_slice(&ops[i].wire);
        }
        let start = Instant::now();
        client.input.get_mut().write_all(&client.output)?;
        for &i in batch {
            stats.observe(c, i, &ops[i], client.read()?);
        }
        stats.samples.push(start.elapsed().as_nanos() as u64);
    }
    Ok(())
}

fn populate(control: &mut Client, c: &Config, ops: &[Op]) -> io::Result<()> {
    if c.data() {
        for group in ops.chunks(128) {
            control.output.clear();
            for op in group.iter().skip(1).step_by(2) {
                control.output.extend_from_slice(&op.wire);
            }
            control.input.get_mut().write_all(&control.output)?;
            for op in group.iter().skip(1).step_by(2) {
                if control.read()? != op.expected {
                    return Err(Error::other("prepopulation failed"));
                }
            }
        }
    }
    Ok(())
}

fn counters(control: &mut Client, c: &Config, prefix: &str, reset: bool) -> io::Result<()> {
    if c.counter() {
        for i in 0..c.slots() {
            let k = key(prefix, i);
            if reset {
                if control.call(vec![b"SET".to_vec(), k, b"0".to_vec()])?
                    != Frame::SimpleString("OK".into())
                {
                    return Err(Error::other("counter reset failed"));
                }
            } else {
                let n = c.operations * c.clients / c.slots();
                let got = control.call(vec![b"GET".to_vec(), k])?;
                if got != Frame::BulkString(n.to_string().into_bytes()) {
                    return Err(Error::other(format!(
                        "counter {i}: expected {n}, got {got:?}"
                    )));
                }
            }
        }
    }
    Ok(())
}

struct ResultRow {
    port: u16,
    stats: Stats,
    end: Instant,
    reads: usize,
}

fn measure(
    c: &Config,
    ops: &[Op],
    prefix: &str,
    control: &mut Client,
) -> io::Result<(Duration, Vec<ResultRow>)> {
    thread::scope(|scope| {
        let (ready, rx) = mpsc::channel();
        let mut workers = Vec::new();
        let mut gates = Vec::new();
        for id in 0..c.clients {
            let (start, wait) = mpsc::channel();
            gates.push(start);
            let ready = ready.clone();
            workers.push(scope.spawn(move || -> io::Result<ResultRow> {
                let mut client = Client::connect(c.address)?;
                let port = client.input.get_ref().local_addr()?.port();
                let order = plan(c, id, c.operations, false);
                let reads = if c.data() {
                    order.iter().filter(|i| **i % 2 == 0).count()
                } else {
                    0
                };
                let mut warm = Stats::default();
                exercise(&mut client, c, ops, &plan(c, id, c.warmup, true), &mut warm)?;
                if let Some(err) = warm.first_error {
                    return Err(Error::other(err));
                }
                let mut stats = Stats {
                    samples: Vec::with_capacity(c.operations.div_ceil(c.depth)),
                    ..Stats::default()
                };
                client
                    .output
                    .reserve(c.depth * ops.iter().map(|o| o.wire.len()).max().unwrap());
                ready.send(()).map_err(Error::other)?;
                drop(ready);
                wait.recv_timeout(Duration::from_secs(60))
                    .map_err(Error::other)?;
                if let Err(err) = exercise(&mut client, c, ops, &order, &mut stats) {
                    stats.first_error = Some(format!(
                        "worker {id} after {} validated replies: {err}",
                        stats.ok
                    ));
                    stats.unfinished = c.operations - stats.ok - stats.failed;
                }
                let end = Instant::now();
                if stats.first_error.is_none() {
                    client.finish()?;
                }
                Ok(ResultRow {
                    port,
                    stats,
                    end,
                    reads,
                })
            }));
        }
        drop(ready);
        for _ in 0..c.clients {
            if rx.recv_timeout(Duration::from_secs(60)).is_err() {
                drop(gates);
                for handle in workers {
                    if let Ok(Err(err)) = handle.join() {
                        return Err(err);
                    }
                }
                return Err(Error::other("worker failed before start"));
            }
        }
        // Workers are idle, so no warmup increment can race the reset.
        counters(control, c, prefix, true)?;
        let start = Instant::now();
        for gate in gates {
            gate.send(()).map_err(Error::other)?;
        }
        let rows = workers
            .into_iter()
            .map(|h| h.join().map_err(|_| Error::other("worker panic"))?)
            .collect::<io::Result<Vec<_>>>()?;
        let elapsed = rows.iter().map(|r| r.end).max().unwrap() - start;
        Ok((elapsed, rows))
    })
}

fn percentile(sorted: &[u64], p: usize) -> Option<u64> {
    sorted
        .get((sorted.len() * p).div_ceil(100).checked_sub(1)?)
        .copied()
}

fn rate(n: usize, time: Duration) -> f64 {
    n as f64 / time.as_secs_f64()
}

const HEADER: &str = "workload,clients,operations,keys,value_bytes,warmup,seed,depth,width,reads,writes,completed,successful,failed,unfinished,elapsed_ns,commands_s,key_ops_s,mib_s,batches,min_ns,mean_ns,p50_ns,p95_ns,p99_ns,max_ns,ports";

fn csv(c: &Config, d: Duration, rows: &mut [ResultRow]) -> String {
    let mut samples = Vec::new();
    let (mut ok, mut failed, mut reads) = (0, 0, 0);
    let mut ports = Vec::new();
    let mut unfinished = 0;
    for r in rows {
        samples.append(&mut r.stats.samples);
        ports.push(r.port.to_string());
        ok += r.stats.ok;
        failed += r.stats.failed;
        unfinished += r.stats.unfinished;
        reads += r.reads;
    }
    samples.sort_unstable();
    let avg = samples.iter().map(|n| *n as f64).sum::<f64>() / samples.len().max(1) as f64;
    let q = |p| percentile(&samples, p).unwrap_or(0);
    let r = rate(ok, d);
    let size = if c.data() { c.size } else { 0 };
    let keys = if c.workload == "ping" {
        0
    } else {
        c.slots() * c.width()
    };
    let writes = if keys > 0 {
        c.operations * c.clients - reads
    } else {
        0
    };
    format!(
        "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:.3},{:.3},{:.3},{},{},{:.3},{},{},{},{},{}",
        c.workload,
        c.clients,
        c.operations,
        keys,
        size,
        c.warmup,
        c.seed,
        c.depth,
        c.width(),
        reads,
        writes,
        ok + failed,
        ok,
        failed,
        unfinished,
        d.as_nanos(),
        r,
        if keys > 0 { r * c.width() as f64 } else { 0.0 },
        r * (size * c.width()) as f64 / 1048576.0,
        samples.len(),
        samples.first().copied().unwrap_or(0),
        avg,
        q(50),
        q(95),
        q(99),
        q(100),
        ports.join("|")
    )
}

fn main() -> io::Result<()> {
    let c = Config::parse(std::env::args().skip(1))?;
    let prefix = format!(
        "b{:016x}:",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    );
    // The comparison runner owns a fresh server and can match key bytes across engines.
    let prefix = std::env::var("FERRUMDB_BENCH_PREFIX").unwrap_or(prefix);
    let ops = prepare(&c, &prefix);
    let mut control = Client::connect(c.address)?;
    populate(&mut control, &c, &ops)?;
    if c.duration_ms > 0 {
        return tail::run(&c, &ops, &prefix, &mut control);
    }
    let (elapsed, mut rows) = measure(&c, &ops, &prefix, &mut control)?;
    println!("{HEADER}\n{}", csv(&c, elapsed, &mut rows));
    for r in rows {
        if let Some(error) = r.stats.first_error {
            return Err(Error::other(error));
        }
    }
    counters(&mut control, &c, &prefix, false)?;
    control.finish()
}
