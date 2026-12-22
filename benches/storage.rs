//! Single-threaded benchmarks of the public storage API.
use std::collections::HashMap;
use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use ferrumdb::storage::{StorageError, Store, Value};

mod common;
use common::{
    BLOCK, Group, Key, N, SEED, SIZE, blocks, filled, group, key, keys, reads, shuffle, value,
};

fn config() -> Criterion {
    Criterion::default()
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .sample_size(40)
        .nresamples(20_000)
        .confidence_level(0.95)
}

criterion_group! {
    name = storage;
    config = config();
    targets = controls, basic, scaling, payloads, multi, integers, append, accounting, reference, mixed
}
criterion_main!(storage);

fn controls(c: &mut Criterion) {
    let mut g = group(c, "control");
    let order = keys(0, N);
    let stats = filled(N, SIZE).stats();
    g.bench_function("cursor", reads(&order, |k| k.as_ptr()));
    g.bench_function("copy_stats", |b| b.iter(|| *black_box(&stats)));
    for width in [16, BLOCK] {
        g.bench_function(BenchmarkId::new("block", width), |b| {
            blocks(b, width, |count| {
                let start = Instant::now();
                for k in &order[..count] {
                    black_box(k);
                }
                start.elapsed()
            });
        });
    }
}

// Use the same driver, borrowed reads, owned inputs and timed drops in A/H.
// Static dispatch keeps the adapter out of the dynamic dispatch path.
trait Table {
    fn lookup(&mut self, k: &[u8]) -> Option<&Vec<u8>>;
    fn put(&mut self, k: Vec<u8>, bytes: Vec<u8>) -> Option<Vec<u8>>;
    fn remove_key(&mut self, k: &[u8]) -> Option<Vec<u8>>;
}

impl Table for Store {
    fn lookup(&mut self, k: &[u8]) -> Option<&Vec<u8>> {
        self.get(k).map(|Value::String(v)| v)
    }

    fn put(&mut self, k: Vec<u8>, bytes: Vec<u8>) -> Option<Vec<u8>> {
        self.set(k, Value::String(bytes)).map(|Value::String(v)| v)
    }

    fn remove_key(&mut self, k: &[u8]) -> Option<Vec<u8>> {
        self.delete(k).map(|Value::String(v)| v)
    }
}

type Raw = HashMap<Vec<u8>, Vec<u8>>;

impl Table for Raw {
    fn lookup(&mut self, k: &[u8]) -> Option<&Vec<u8>> {
        self.get(k)
    }

    fn put(&mut self, k: Vec<u8>, bytes: Vec<u8>) -> Option<Vec<u8>> {
        self.insert(k, bytes)
    }

    fn remove_key(&mut self, k: &[u8]) -> Option<Vec<u8>> {
        self.remove(k)
    }
}

// Insert into a disjoint range or replace equal-sized existing values.
// Drop returned values inside timing. Restore inserted keys to absent outside.
fn writes(g: &mut Group, table: &mut impl Table, n: usize, bytes: usize, param: usize) {
    for (op, insert) in [("insert", true), ("overwrite", false)] {
        let order = keys(if insert { n } else { 0 }, n);
        let k = &order[0];
        let old = table.put(k.to_vec(), vec![0xcd; bytes]);
        assert_eq!(old.is_none(), insert);
        assert_eq!(table.lookup(k).unwrap(), &vec![0xcd; bytes]);
        if insert {
            table.remove_key(k).unwrap();
        }
        g.bench_function(BenchmarkId::new(op, param), |b| {
            let mut cycle = order.iter().cycle();
            blocks(b, BLOCK.min(n), |count| {
                let selected: Vec<_> = cycle.by_ref().take(count).collect();
                let mut inputs: Vec<_> = selected
                    .iter()
                    .map(|k| (k.to_vec(), vec![0xcd; bytes]))
                    .collect();
                let start = Instant::now();
                for (k, v) in inputs.drain(..) {
                    black_box(table.put(k, v));
                }
                let elapsed = start.elapsed();
                if insert {
                    for k in selected {
                        assert!(table.remove_key(k).is_some());
                    }
                }
                elapsed
            });
        });
    }
}

fn comparison(g: &mut Group, table: &mut impl Table) {
    let hits = keys(0, N);
    let misses = keys(N, N);
    assert!(hits.iter().all(|k| table.lookup(k).is_some()));
    assert!(misses.iter().all(|k| table.lookup(k).is_none()));
    for (op, order) in [("get_hit", &hits), ("get_miss", &misses)] {
        g.bench_function(
            BenchmarkId::new(op, N),
            reads(order, |k| {
                black_box(table.lookup(k));
            }),
        );
    }
    writes(g, table, N, SIZE, N);
    g.bench_function(BenchmarkId::new("delete_hit", N), |b| {
        let mut cycle = hits.iter().cycle();
        blocks(b, BLOCK, |count| {
            let selected: Vec<_> = cycle.by_ref().take(count).collect();
            let start = Instant::now();
            for k in &selected {
                black_box(table.remove_key(k.as_slice()));
            }
            let elapsed = start.elapsed();
            for k in selected {
                assert!(table.put(k.to_vec(), vec![0xab; SIZE]).is_none());
            }
            elapsed
        });
    });
}

fn reference(c: &mut Criterion) {
    let mut table = Raw::new();
    for i in 0..N {
        assert!(table.insert(key(i).to_vec(), vec![0xab; SIZE]).is_none());
    }
    comparison(&mut group(c, "H_hashmap"), &mut table);
    assert_eq!(table.len(), N);
}

fn basic(c: &mut Criterion) {
    let mut g = group(c, "A_basic");
    let mut store = filled(N, SIZE);
    comparison(&mut g, &mut store);
    assert_eq!(store.len(), N);
    let hits = keys(0, N);
    let misses = keys(N, N);
    for (op, order) in [("contains_hit", &hits), ("contains_miss", &misses)] {
        g.bench_function(
            BenchmarkId::new(op, N),
            reads(order, |k| store.contains_key(k)),
        );
    }
    g.bench_function(
        BenchmarkId::new("delete_miss", N),
        reads(&misses, |k| store.delete(k)),
    );
    for (op, size) in [("overwrite_smaller", 16), ("overwrite_larger", 256)] {
        g.bench_function(BenchmarkId::new(op, N), |b| {
            let mut cycle = hits.iter().cycle();
            blocks(b, BLOCK, |count| {
                let selected: Vec<_> = cycle.by_ref().take(count).collect();
                let mut inputs: Vec<_> = selected
                    .iter()
                    .map(|k| (k.to_vec(), Value::String(vec![1; size])))
                    .collect();
                let start = Instant::now();
                for (k, v) in inputs.drain(..) {
                    black_box(store.set(k, v));
                }
                let elapsed = start.elapsed();
                for k in selected {
                    let Some(Value::String(old)) =
                        store.set(k.to_vec(), Value::String(vec![0; SIZE]))
                    else {
                        panic!("missing replacement");
                    };
                    assert_eq!(old.len(), size);
                }
                elapsed
            });
        });
    }
    for (op, nx, success) in [
        ("nx_success", true, true),
        ("nx_reject", true, false),
        ("xx_success", false, true),
        ("xx_reject", false, false),
    ] {
        let order = if nx == success { &misses } else { &hits };
        let apply = |s: &mut Store, k, v| {
            if nx {
                s.set_if_absent(k, v)
            } else {
                s.set_if_present(k, v)
            }
        };
        assert_eq!(
            apply(&mut store, order[0].to_vec(), Value::String(vec![2; SIZE])),
            success
        );
        if nx && success {
            store.delete(&order[0]).unwrap();
        }
        g.bench_function(BenchmarkId::new(op, N), |b| {
            let mut cycle = order.iter().cycle();
            blocks(b, BLOCK, |count| {
                let selected: Vec<_> = cycle.by_ref().take(count).collect();
                let mut inputs: Vec<_> = selected
                    .iter()
                    .map(|k| (k.to_vec(), Value::String(vec![2; SIZE])))
                    .collect();
                let start = Instant::now();
                for (k, v) in inputs.drain(..) {
                    black_box(apply(&mut store, k, v));
                }
                let elapsed = start.elapsed();
                if nx && success {
                    for k in selected {
                        store.delete(k).unwrap();
                    }
                }
                elapsed
            });
        });
        assert_eq!(store.len(), N);
    }
}

const DATASETS: [usize; 4] = [1_000, N, 100_000, 1_000_000];

fn scaling(c: &mut Criterion) {
    let mut g = group(c, "B_scale");
    for n in DATASETS {
        let mut store = filled(n, SIZE);
        let hits = keys(0, n);
        let misses = keys(n, n);
        assert!(hits.iter().all(|k| store.get(k).is_some()));
        assert!(misses.iter().all(|k| store.get(k).is_none()));
        for (suffix, count) in [("hot", 1), ("shuffled", n)] {
            let hit = &hits[..count];
            let miss = &misses[..count];
            for (op, order) in [("get_hit", hit), ("get_miss", miss)] {
                g.bench_function(
                    BenchmarkId::new(format!("{op}_{suffix}"), n),
                    reads(order, |k| {
                        black_box(store.get(k));
                    }),
                );
            }
            g.bench_function(
                BenchmarkId::new(format!("contains_{suffix}"), n),
                reads(hit, |k| store.contains_key(k)),
            );
        }
        let mut cycle = hits.iter().cycle();
        g.bench_function(BenchmarkId::new("overwrite_shuffled", n), |b| {
            b.iter_batched(
                || (cycle.next().unwrap().to_vec(), Value::String(vec![1; SIZE])),
                |(k, v)| {
                    black_box(store.set(k, v));
                },
                BatchSize::NumIterations(BLOCK as u64),
            );
        });
        assert_eq!(store.stats().dataset_bytes(), n * (16 + SIZE));
    }
}

fn accounting(c: &mut Criterion) {
    let mut g = group(c, "G_accounting");
    let mut datasets = String::from("entries,logical_bytes,buffer_bytes,map_capacity\n");
    for n in DATASETS {
        let store = filled(n, SIZE);
        let s = store.stats();
        datasets.push_str(&format!(
            "{n},{},{},{}\n",
            s.dataset_bytes(),
            s.buffer_capacity_bytes(),
            s.map_capacity
        ));
        g.bench_function(BenchmarkId::new("stats", n), |b| {
            b.iter(|| black_box(&store).stats())
        });
        assert_eq!(store.stats(), s);
    }
    std::fs::create_dir_all("target").unwrap();
    std::fs::write("target/storage-datasets.csv", datasets).unwrap();
}

fn payloads(c: &mut Criterion) {
    let mut g = group(c, "C_payload");
    for bytes in [16, 128, 1024, 16_384, 1_048_576] {
        let n = 1024.min(16 * 1024 * 1024 / bytes);
        let mut store = filled(n, bytes);
        let order = keys(0, n);
        assert!(order.iter().all(|k| value(&mut store, k).len() == bytes));
        g.throughput(Throughput::Bytes(bytes as u64));
        g.bench_function(
            BenchmarkId::new("get_copy", bytes),
            reads(&order, |k| value(&mut store, k).clone()),
        );
        g.throughput(Throughput::Elements(1));
        g.bench_function(
            BenchmarkId::new("get_borrowed", bytes),
            reads(&order, |k| {
                black_box(store.get(k));
            }),
        );
        writes(&mut g, &mut store, n, bytes, bytes);
        assert_eq!(store.len(), n);
        drop(store);
        append_case(&mut g, "append_grow", n, bytes, bytes);
    }
}

fn append(c: &mut Criterion) {
    let mut g = group(c, "F_append");
    for bytes in [16, 16_384] {
        for op in ["missing", "spare", "grow"] {
            append_case(&mut g, op, BLOCK, SIZE, bytes);
        }
    }
}

fn append_case(g: &mut Group, op: &str, n: usize, prefix: usize, bytes: usize) {
    let missing = op == "missing";
    let spare = op == "spare";
    let mut store = filled(n, prefix);
    let order = keys(if missing { n } else { 0 }, n);
    let suffix: Vec<u8> = (0..=255).cycle().take(bytes).collect();
    let initial = || {
        let mut v = Vec::with_capacity(if spare { prefix + bytes } else { prefix });
        v.resize(prefix, 0xab);
        Value::String(v)
    };
    let k = &order[0];
    let before = if missing {
        assert!(!store.contains_key(k));
        0
    } else {
        store.set(k.to_vec(), initial()).unwrap();
        let capacity = value(&mut store, k).capacity();
        assert_eq!(capacity >= prefix + bytes, spare);
        capacity
    };
    let base = if missing { 0 } else { prefix };
    assert_eq!(store.append(k.to_vec(), suffix.clone()), Ok(base + bytes));
    let v = value(&mut store, k);
    let after = v.capacity();
    assert_eq!(&v[..base], vec![0xab; base]);
    assert_eq!(&v[base..], suffix);
    assert!(after >= base + bytes);
    assert_eq!(after == before, spare);
    println!("append check {op} prefix={base} suffix={bytes} capacity={before}->{after}");
    if missing {
        store.delete(k).unwrap();
    }
    g.bench_function(BenchmarkId::new(op, bytes), |b| {
        let mut cycle = order.iter().cycle();
        blocks(b, BLOCK.min(n), |count| {
            let selected: Vec<_> = cycle.by_ref().take(count).collect();
            let mut inputs: Vec<_> = selected
                .iter()
                .map(|&k| {
                    if !missing {
                        store.set(k.to_vec(), initial()).unwrap();
                    }
                    (k.to_vec(), suffix.clone())
                })
                .collect();
            let start = Instant::now();
            for (k, v) in inputs.drain(..) {
                let _ = black_box(store.append(k, v));
            }
            let elapsed = start.elapsed();
            for k in selected {
                assert_eq!(store.strlen(k), base + bytes);
                if missing {
                    store.delete(k).unwrap();
                }
            }
            elapsed
        });
    });
    assert_eq!(store.len(), n);
}

fn multi(c: &mut Criterion) {
    let mut g = group(c, "D_multi");
    let mut store = filled(N, SIZE);
    let order = keys(0, N);
    for size in [1, 10, 100, 1000] {
        g.throughput(Throughput::Elements(size as u64));
        for pattern in ["present", "half_missing", "duplicates"] {
            if size == 1 && pattern != "present" {
                continue;
            }
            // Repeat a fixed set of disjoint batches. Even tiny deletions share
            // one clock interval across at least BLOCK key occurrences.
            let width = BLOCK.div_ceil(size);
            let mut requests = order[..width * size].to_vec();
            for (i, pair) in requests.chunks_mut(2).enumerate() {
                match pattern {
                    "half_missing" => pair[1] = key(N + i),
                    "duplicates" => pair[1] = pair[0],
                    _ => {}
                }
            }
            let borrowed: Vec<_> = requests.iter().map(Key::as_slice).collect();
            let batches: Vec<_> = borrowed.chunks_exact(size).collect();
            let expected = if pattern == "half_missing" {
                size / 2
            } else {
                size
            };
            let unique = if pattern == "present" { size } else { size / 2 };
            let id = |op: &str| BenchmarkId::new(format!("{op}_{pattern}"), size);
            for batch in &batches {
                assert_eq!(store.exists(batch), expected);
                let singles: Vec<_> = batch
                    .iter()
                    .map(|k| store.get(k).map(|Value::String(v)| v.clone()))
                    .collect();
                let values = store.mget(batch);
                assert_eq!(values.len(), size);
                for (single, v) in singles.iter().zip(values) {
                    assert_eq!(v.map(|Value::String(bytes)| bytes), single.as_ref());
                }
            }
            g.bench_function(id("mget"), |b| {
                let mut cycle = batches.iter().cycle();
                b.iter(|| {
                    black_box(store.mget(black_box(cycle.next().unwrap())));
                });
            });
            g.bench_function(id("exists"), |b| {
                let mut cycle = batches.iter().cycle();
                b.iter(|| store.exists(black_box(cycle.next().unwrap())));
            });
            let pairs = |batch: &[&[u8]]| {
                batch
                    .iter()
                    .enumerate()
                    .map(|(i, k)| (k.to_vec(), Value::String(vec![i as u8; SIZE])))
                    .collect::<Vec<_>>()
            };
            let uninsert = |store: &mut Store, batch: &[&[u8]]| {
                if pattern == "half_missing" {
                    for k in batch.iter().skip(1).step_by(2) {
                        store.delete(k).unwrap();
                    }
                }
            };
            store.mset(pairs(batches[0]));
            assert_eq!(value(&mut store, batches[0][size - 1])[0], (size - 1) as u8);
            uninsert(&mut store, batches[0]);
            g.bench_function(id("mset"), |b| {
                blocks(b, width, |count| {
                    let mut inputs: Vec<_> =
                        batches[..count].iter().map(|batch| pairs(batch)).collect();
                    let start = Instant::now();
                    for pairs in inputs.drain(..) {
                        store.mset(black_box(pairs));
                    }
                    let elapsed = start.elapsed();
                    for batch in &batches[..count] {
                        uninsert(&mut store, batch);
                    }
                    assert_eq!(store.len(), N);
                    elapsed
                });
            });
            let restore = |store: &mut Store, count: usize| {
                assert_eq!(store.len(), N - unique * count);
                for batch in &batches[..count] {
                    let step = if pattern == "present" { 1 } else { 2 };
                    for k in batch.iter().step_by(step) {
                        assert!(
                            store
                                .set(k.to_vec(), Value::String(vec![0xab; SIZE]))
                                .is_none()
                        );
                    }
                }
                assert_eq!(store.len(), N);
            };
            assert_eq!(store.delete_many(batches[0]), unique);
            restore(&mut store, 1);
            g.bench_function(id("delete_many"), |b| {
                blocks(b, width, |count| {
                    let start = Instant::now();
                    for batch in &batches[..count] {
                        black_box(store.delete_many(black_box(batch)));
                    }
                    let elapsed = start.elapsed();
                    restore(&mut store, count);
                    elapsed
                });
            });
        }
    }
}

fn integers(c: &mut Criterion) {
    let mut g = group(c, "E_integer");
    for (op, delta) in [("incr", 1), ("decr", -1), ("incrby", 7), ("decrby", -7)] {
        let apply = |s: &mut Store, k| match op {
            "incr" => s.incr(k),
            "decr" => s.decr(k),
            "incrby" => s.incr_by(k, 7),
            "decrby" => s.decr_by(k, 7),
            _ => unreachable!(),
        };
        for (case, initial) in [
            ("small", "42"),
            ("large", "123456789012345678"),
            ("missing", ""),
            ("width", if delta > 0 { "99" } else { "100" }),
            ("invalid", "1x"),
            (
                "overflow",
                if delta > 0 {
                    "9223372036854775807"
                } else {
                    "-9223372036854775808"
                },
            ),
        ] {
            let missing = case == "missing";
            let mut store = filled(BLOCK, SIZE);
            let order = keys(if missing { BLOCK } else { 0 }, BLOCK);
            let reset = |store: &mut Store, k: &Key| {
                if missing {
                    store.delete(k);
                } else {
                    store
                        .set(k.to_vec(), Value::String(initial.as_bytes().to_vec()))
                        .unwrap();
                }
            };
            let k = &order[0];
            reset(&mut store, k);
            let expected = match case {
                "overflow" => Err(StorageError::IntegerOverflow),
                "invalid" => Err(StorageError::InvalidInteger),
                "missing" => Ok(delta),
                _ => Ok(initial.parse::<i64>().unwrap() + delta),
            };
            assert_eq!(apply(&mut store, k.to_vec()), expected);
            let text = expected.map_or_else(|_| initial.to_owned(), |v| v.to_string());
            assert_eq!(value(&mut store, k), text.as_bytes());
            reset(&mut store, k);
            g.bench_function(BenchmarkId::new(op, case), |b| {
                blocks(b, BLOCK, |count| {
                    let mut inputs: Vec<_> = order[..count]
                        .iter()
                        .map(|k| {
                            reset(&mut store, k);
                            k.to_vec()
                        })
                        .collect();
                    let start = Instant::now();
                    for k in inputs.drain(..) {
                        let _ = black_box(apply(&mut store, k));
                    }
                    let elapsed = start.elapsed();
                    assert_eq!(value(&mut store, &order[count - 1]), text.as_bytes());
                    elapsed
                });
            });
        }
    }
}

fn mixed(c: &mut Criterion) {
    let mut g = group(c, "I_mixed");
    g.throughput(Throughput::Elements(N as u64));
    let order = keys(0, N);
    for percent in [95, 50, 20] {
        let mut store = filled(N, SIZE);
        let mut is_read = vec![false; N];
        is_read[..N * percent / 100].fill(true);
        shuffle(&mut is_read, SEED ^ 0xbeef);
        let trace: Vec<_> = order.iter().zip(is_read).collect();
        let prepare = || {
            trace
                .iter()
                .filter(|(_, read)| !read)
                .map(|(k, _)| (k.to_vec(), Value::String(vec![0xcd; SIZE])))
                .collect::<Vec<_>>()
        };
        let writes = N - N * percent / 100;
        assert_eq!(prepare().len(), writes);
        assert!(order.iter().all(|k| store.contains_key(k)));
        let execute = |store: &mut Store, inputs: &mut Vec<_>| {
            let mut inputs = inputs.drain(..);
            for &(k, read) in &trace {
                if read {
                    black_box(store.get(k));
                } else {
                    let (k, v) = inputs.next().unwrap();
                    black_box(store.set(k, v));
                }
            }
        };
        execute(&mut store, &mut prepare());
        assert_eq!(store.stats().successful_writes as usize, N + writes);
        for &(k, read) in &trace {
            assert_eq!(value(&mut store, k)[0], if read { 0xab } else { 0xcd });
        }
        g.bench_function(BenchmarkId::new("read_pct", percent), |b| {
            b.iter_batched_ref(
                prepare,
                |inputs| execute(&mut store, inputs),
                BatchSize::PerIteration,
            );
        });
        assert_eq!(store.len(), N);
        assert_eq!(store.stats().dataset_bytes(), N * (16 + SIZE));
    }
}
