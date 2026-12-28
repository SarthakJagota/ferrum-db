use ferrumdb::protocol::{Frame, encode};
use std::io::{self, Error};
use std::net::SocketAddr;

pub struct Config {
    pub address: SocketAddr,
    pub workload: String,
    pub clients: usize,
    pub operations: usize,
    pub keys: usize,
    pub size: usize,
    pub warmup: usize,
    pub seed: u64,
    pub depth: usize,
    pub duration_ms: u64,
    pub rate: u64,
    /// Relative PX lifetime on every SET. Zero writes persistent keys.
    pub ttl_ms: u64,
}

impl Config {
    pub fn parse(args: impl Iterator<Item = String>) -> io::Result<Self> {
        let mut host = "127.0.0.1".to_string();
        let mut port = 6380;
        let mut c = Self {
            address: SocketAddr::from(([127, 0, 0, 1], port)),
            workload: "ping".into(),
            clients: 1,
            operations: 50000,
            keys: 10000,
            size: 64,
            warmup: 500,
            seed: 314159,
            depth: 1,
            duration_ms: 0,
            rate: 0,
            ttl_ms: 0,
        };
        let mut duration_set = false;
        let mut operations_set = false;
        let mut args = args;
        while let Some(flag) = args.next() {
            let x = args
                .next()
                .ok_or_else(|| Error::other(format!("missing value for {flag}")))?;
            let bad = || Error::other(format!("invalid option {flag} {x}"));
            match flag.as_str() {
                "--host" => host = x,
                "--port" => port = x.parse().map_err(|_| bad())?,
                "--workload" => c.workload = x,
                "--clients" => c.clients = x.parse().map_err(|_| bad())?,
                "--operations" => {
                    operations_set = true;
                    c.operations = x.parse().map_err(|_| bad())?;
                }
                "--duration-ms" => {
                    duration_set = true;
                    c.duration_ms = x.parse().map_err(|_| bad())?;
                }
                "--rate" => c.rate = x.parse().map_err(|_| bad())?,
                "--ttl-ms" => c.ttl_ms = x.parse().map_err(|_| bad())?,
                "--keys" => c.keys = x.parse().map_err(|_| bad())?,
                "--size" => c.size = x.parse().map_err(|_| bad())?,
                "--warmup" => c.warmup = x.parse().map_err(|_| bad())?,
                "--seed" => c.seed = x.parse().map_err(|_| bad())?,
                "--depth" => c.depth = x.parse().map_err(|_| bad())?,
                _ => return Err(bad()),
            }
        }
        if (duration_set
            && (operations_set
                || !(1..=30000).contains(&c.duration_ms)
                || (c.depth != 1
                    && (c.rate != 0 || !matches!(c.workload.as_str(), "get" | "set" | "shared")))
                || !matches!(
                    c.workload.as_str(),
                    "ping" | "get" | "shared" | "independent" | "set" | "read-heavy"
                )
                || c.clients > 64
                || c.warmup > 10000))
            || (c.rate > 0 && (!duration_set || c.rate > 200000 || c.workload != "get"))
        {
            return Err(Error::other("invalid duration or arrival workload"));
        }
        // Lifetimes must outlast any run, since every read is checked for a hit.
        if c.ttl_ms != 0
            && (!(60_000..=86_400_000).contains(&c.ttl_ms)
                || !matches!(c.workload.as_str(), "get" | "set" | "read-heavy"))
        {
            return Err(Error::other("invalid lifetime workload"));
        }
        let ip = host
            .parse()
            .map_err(|_| Error::other("use a numeric host address"))?;
        c.address = SocketAddr::new(ip, port);
        if !matches!(
            c.workload.as_str(),
            "ping"
                | "get"
                | "set"
                | "read-heavy"
                | "balanced"
                | "write-heavy"
                | "shared"
                | "independent"
                | "mget"
                | "mset"
        ) || port == 0
            || !(1..=256).contains(&c.clients)
            || !(1..=256).contains(&c.depth)
            || c.operations == 0
            || c.operations
                .saturating_add(c.warmup)
                .saturating_mul(c.clients)
                > 4_000_000
            || !(1..=100_000).contains(&c.keys)
            || !(1..=65536).contains(&c.size)
            || c.keys.checked_rem(c.width()) != Some(0)
            || c.keys * c.size > 32 * 1024 * 1024
            || c.depth * c.width() * (c.size + 96) > 256 * 1024
        {
            return Err(Error::other(
                "invalid workload or bounds, see docs/network-benchmarks.md",
            ));
        }
        Ok(c)
    }
    pub fn width(&self) -> usize {
        if matches!(self.workload.as_str(), "mget" | "mset") {
            4
        } else {
            1
        }
    }
    pub fn counter(&self) -> bool {
        matches!(self.workload.as_str(), "shared" | "independent")
    }
    pub fn data(&self) -> bool {
        !self.counter() && self.workload != "ping"
    }
    pub fn slots(&self) -> usize {
        match self.workload.as_str() {
            "shared" | "ping" => 1,
            "independent" => self.clients,
            _ => self.keys / self.width(),
        }
    }
}

// SplitMix64. A distinct deterministic stream per client.
fn next(seed: &mut u64) -> u64 {
    *seed = seed.wrapping_add(0x9e3779b97f4a7c15);
    let mut x = *seed;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}

pub struct Op {
    pub wire: Vec<u8>,
    pub expected: Frame,
}

pub fn request(parts: Vec<Vec<u8>>) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode(
        &Frame::Array(parts.into_iter().map(Frame::BulkString).collect()),
        &mut bytes,
    )
    .unwrap();
    bytes
}

pub fn key(prefix: &str, i: usize) -> Vec<u8> {
    format!("{prefix}{i:06}").into_bytes()
}

pub fn prepare(c: &Config, prefix: &str) -> Vec<Op> {
    let mut ops = Vec::new();
    for i in 0..c.slots() {
        if c.counter() || !c.data() {
            let parts = if c.counter() {
                vec![b"INCR".to_vec(), key(prefix, i)]
            } else {
                vec![b"PING".to_vec()]
            };
            ops.push(Op {
                wire: request(parts),
                expected: Frame::SimpleString("PONG".into()),
            });
            continue;
        }
        let multi = c.width() > 1;
        let mut get = vec![if multi {
            b"MGET".to_vec()
        } else {
            b"GET".to_vec()
        }];
        let mut set = vec![if multi {
            b"MSET".to_vec()
        } else {
            b"SET".to_vec()
        }];
        let mut values = Vec::new();
        for j in i * c.width()..(i + 1) * c.width() {
            let k = key(prefix, j);
            let mut seed = c.seed ^ j as u64;
            let value: Vec<u8> = (0..c.size).map(|_| next(&mut seed) as u8).collect();
            get.push(k.clone());
            set.extend([k, value.clone()]);
            values.push(Frame::BulkString(value));
        }
        if c.ttl_ms != 0 {
            set.extend([b"PX".to_vec(), c.ttl_ms.to_string().into_bytes()]);
        }
        ops.push(Op {
            wire: request(get),
            expected: if multi {
                Frame::Array(values)
            } else {
                values.pop().unwrap()
            },
        });
        ops.push(Op {
            wire: request(set),
            expected: Frame::SimpleString("OK".into()),
        });
    }
    ops
}

// For mixed workloads shuffle each group of ten, preserving exact proportions
// for complete groups. Entry 2*i is a read, 2*i+1 a write to the same slot.
pub fn plan(c: &Config, id: usize, n: usize, warm: bool) -> Vec<usize> {
    if !c.data() {
        return vec![id % c.slots(); n];
    }
    let writes = match c.workload.as_str() {
        "set" | "mset" => 10,
        "read-heavy" => 1,
        "balanced" => 5,
        "write-heavy" => 9,
        _ => 0,
    };
    let mut seed = c.seed.wrapping_add((2 * id + usize::from(warm)) as u64);
    let mut out = Vec::with_capacity(n);
    let mut mix = [0; 10];
    while out.len() < n {
        for (i, v) in mix.iter_mut().enumerate() {
            *v = usize::from(i < writes);
        }
        for i in (1..10).rev() {
            mix.swap(i, (next(&mut seed) % (i + 1) as u64) as usize);
        }
        for &write in mix.iter().take(n - out.len()) {
            out.push(2 * (next(&mut seed) % c.slots() as u64) as usize + write);
        }
    }
    out
}
