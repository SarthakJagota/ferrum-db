//! Fixtures shared by the FerrumDB and std::collections benchmarks.
use std::hint::black_box;
use std::time::Duration;

use criterion::{
    Bencher, BenchmarkGroup, Criterion, SamplingMode, Throughput, measurement::WallTime,
};
use ferrumdb::storage::{Store, Value};

pub const N: usize = 10_000;
pub const SIZE: usize = 64;
pub const BLOCK: usize = 128;
pub const SEED: u64 = 0x4f52_4553_5444_4231;
pub type Key = [u8; 16];
pub type Group<'a> = BenchmarkGroup<'a, WallTime>;

pub fn group<'a>(c: &'a mut Criterion, name: &str) -> Group<'a> {
    let mut g = c.benchmark_group(name);
    g.sampling_mode(SamplingMode::Flat);
    g.throughput(Throughput::Elements(1));
    g
}

pub fn key(i: usize) -> Key {
    let id = i as u64;
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&id.to_le_bytes());
    bytes[8..].copy_from_slice(&id.wrapping_mul(0x9e37_79b9_7f4a_7c15).to_be_bytes());
    bytes
}

// Fisher-Yates with a fixed xorshift64 stream. Only fixture order is seeded.
// Both tables retain the standard library's randomized hash builder.
pub fn shuffle<T>(items: &mut [T], mut state: u64) {
    for i in (1..items.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        items.swap(i, (state % (i as u64 + 1)) as usize);
    }
}

pub fn keys(start: usize, n: usize) -> Vec<Key> {
    let mut keys = (start..start + n).map(key).collect::<Vec<_>>();
    shuffle(&mut keys, SEED);
    keys
}

pub fn filled(n: usize, bytes: usize) -> Store {
    let mut store = Store::new();
    for i in 0..n {
        assert!(
            store
                .set(key(i).to_vec(), Value::String(vec![0xab; bytes]))
                .is_none()
        );
    }
    let stats = store.stats();
    assert_eq!(stats.key_count, n);
    assert_eq!(stats.dataset_bytes(), n * (16 + bytes));
    assert!(stats.buffer_capacity_bytes() >= stats.dataset_bytes());
    store
}

pub fn value<'a>(store: &'a mut Store, key: &[u8]) -> &'a Vec<u8> {
    let Value::String(bytes) = store.get(key).expect("fixture key");
    bytes
}

// Keep the cursor across Criterion samples, even if a sample is shorter
// than a traversal. A one-element slice exercises the same hot-key loop.
pub fn reads<'a, T>(
    keys: &'a [Key],
    mut read: impl FnMut(&[u8]) -> T + 'a,
) -> impl FnMut(&mut Bencher) + 'a {
    let mut cycle = keys.iter().cycle();
    move |b| b.iter(|| read(black_box(cycle.next().unwrap().as_slice())))
}

// Each callback times only its inner loop. Criterion still sees setup time
// during warm-up for iteration calibration. Never round up a partial block.
pub fn blocks(b: &mut Bencher, width: usize, mut run: impl FnMut(usize) -> Duration) {
    assert!(width > 0);
    b.iter_custom(|mut remaining| {
        let mut time = Duration::ZERO;
        while remaining > 0 {
            let count = remaining.min(width as u64);
            time += run(count as usize);
            remaining -= count;
        }
        time
    });
}
