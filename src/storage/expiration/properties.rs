//! An independent four-slot model. Advancing time does not touch any slot.
use super::*;
use crate::command::execute;
use crate::protocol::Frame;
use crate::storage::{StorageError, Value};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed, TestRunner};
use std::cell::Cell;
use std::sync::atomic::Ordering::Relaxed;

const KEYS: [&[u8]; 4] = [b"", b"counter", b"\0", b"\xff\0"];

#[derive(Clone, Debug)]
struct Record {
    bytes: Vec<u8>,
    deadline: Option<u64>,
}

impl Record {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            deadline: None,
        }
    }
}

#[derive(Default)]
struct Model {
    slots: [Option<Record>; 4],
    now: u64,
    lazy: u64,
    immediate: u64,
    active: u64,
    cycles: u64,
    deleted: u64,
    writes: u64,
    rejected: u64,
    failures: u64,
    peak: usize,
    budget: usize,
    oom: u64,
    pressure: u64,
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Set,
    SetEx,
    SetPx,
    SetExat,
    SetPxat,
    SetKeep,
    Nx,
    Xx,
    Get,
    Delete,
    Exists,
    Mget,
    Mset,
    Append,
    Add,
    Subtract,
    Assign,
    Remove,
    Expire,
    Pexpire,
    Ttl,
    Pttl,
    Persist,
    Advance,
    Rewind,
    Active,
}

fn operation() -> impl Strategy<Value = Op> {
    use Op::*;
    proptest::sample::select(vec![
        Set, SetEx, SetPx, SetExat, SetPxat, SetKeep, Nx, Xx, Get, Delete, Exists, Mget, Mset,
        Append, Add, Subtract, Assign, Remove, Expire, Pexpire, Ttl, Pttl, Persist, Advance,
        Advance, Rewind, Active, Active,
    ])
}

fn integer(bytes: &[u8]) -> Result<i64, StorageError> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| n.to_string().as_bytes() == bytes)
        .ok_or(StorageError::InvalidInteger)
}

impl Model {
    fn admit(&mut self, mut planned: [Option<Record>; 4]) -> bool {
        let bytes = |slots: &[Option<Record>; 4]| {
            slots
                .iter()
                .zip(KEYS)
                .filter_map(|(record, key)| record.as_ref().map(|r| key.len() + r.bytes.len()))
                .sum::<usize>()
        };
        let fits = |current, next| self.budget == 0 || next <= self.budget || next <= current;
        if !fits(bytes(&self.slots), bytes(&planned)) {
            // This independent model has four slots, fewer than the pressure
            // batch cap. Scan the slots instead of using the deadline index.
            for (index, slot) in self.slots.iter_mut().enumerate() {
                if slot
                    .as_ref()
                    .and_then(|r| r.deadline)
                    .is_some_and(|due| due <= self.now)
                {
                    *slot = None;
                    planned[index] = None;
                    self.pressure += 1;
                }
            }
            if !fits(bytes(&self.slots), bytes(&planned)) {
                self.oom += 1;
                return false;
            }
        }
        self.slots = planned;
        true
    }

    fn put(&mut self, index: usize, record: Record) -> bool {
        let mut planned = self.slots.clone();
        planned[index] = Some(record);
        self.admit(planned)
    }

    fn touch(&mut self, i: usize) {
        if self.slots[i]
            .as_ref()
            .and_then(|r| r.deadline)
            .is_some_and(|d| self.now >= d)
        {
            self.slots[i] = None;
            self.lazy += 1;
        }
    }

    fn lifetime(&self, i: usize) -> Lifetime {
        match &self.slots[i] {
            None => Lifetime::Missing,
            Some(Record { deadline: None, .. }) => Lifetime::Persistent,
            Some(Record {
                deadline: Some(d), ..
            }) => Lifetime::Volatile {
                deadline_ms: *d,
                remaining_ms: d - self.now,
            },
        }
    }

    // Inspect raw records without accidentally reclaiming unvisited keys.
    fn check(&mut self, store: &Store) {
        let stats = store.stats();
        let mut volatile = 0;
        let mut key_bytes = 0;
        let mut value_bytes = 0;
        for (i, key) in KEYS.iter().enumerate() {
            let actual = store.entries.get(*key);
            let expected = &self.slots[i];
            assert_eq!(actual.is_some(), expected.is_some());
            if let Some(record) = expected {
                let entry = actual.unwrap();
                let Value::String(data) = &entry.value;
                assert_eq!(data, &record.bytes);
                assert_eq!(entry.expires_at.map(NonZeroU64::get), record.deadline);
                let expired = record.deadline.is_some_and(|d| d <= self.now);
                assert_eq!(entry.due(self.now), expired);
                if !expired {
                    assert_eq!(entry.lifetime(self.now), self.lifetime(i));
                }
                volatile += usize::from(record.deadline.is_some());
                key_bytes += key.len();
                value_bytes += record.bytes.len();
            }
        }
        self.peak = self.peak.max(key_bytes + value_bytes);
        assert_eq!(stats.key_count, self.slots.iter().flatten().count());
        assert_eq!(stats.volatile_keys, volatile);
        assert_eq!(stats.persistent_keys(), stats.key_count - volatile);
        assert_eq!(stats.key_bytes, key_bytes);
        assert_eq!(stats.value_bytes, value_bytes);
        assert_eq!(stats.peak_dataset_bytes, self.peak);
        assert_eq!(stats.lazy_expirations, self.lazy);
        assert_eq!(stats.active_expirations, self.active);
        assert_eq!(stats.expiration_cycles, self.cycles);
        assert_eq!(
            stats.expired_keys,
            self.lazy + self.immediate + self.active + self.pressure
        );
        assert_eq!(stats.memory_pressure_expirations, self.pressure);
        assert_eq!(stats.memory_rejections, self.oom);
        assert_eq!(stats.maxmemory, self.budget);
        assert_eq!(
            stats.available_memory_bytes(),
            self.budget.saturating_sub(key_bytes + value_bytes)
        );
        assert_eq!(
            stats.memory_over_budget(),
            self.budget != 0 && key_bytes + value_bytes > self.budget
        );
        let mut expected_index: Vec<_> = self
            .slots
            .iter()
            .zip(KEYS)
            .filter_map(|(record, key)| record.as_ref()?.deadline.map(|deadline| (deadline, key)))
            .collect();
        expected_index.sort_unstable();
        assert_eq!(
            store
                .deadlines
                .records()
                .map(|(d, k)| (d.get(), k.as_slice()))
                .collect::<Vec<_>>(),
            expected_index
        );
        assert_eq!(stats.expiration_index_entries, expected_index.len());
        assert_eq!(
            stats.expiration_index_key_capacity_bytes,
            store
                .deadlines
                .records()
                .map(|(_, k)| k.capacity())
                .sum::<usize>()
        );
        assert_eq!(stats.successful_deletions, self.deleted);
        assert_eq!(stats.successful_writes, self.writes);
        assert_eq!(stats.rejected_conditional_writes, self.rejected);
        assert_eq!(stats.failed_mutations, self.failures);
        assert_eq!(stats.expiration_clock_errors, 0);
        assert_eq!(
            stats.key_capacity_bytes,
            store.entries.keys().map(Vec::capacity).sum::<usize>()
        );
        assert_eq!(
            stats.value_capacity_bytes,
            store
                .entries
                .values()
                .map(|e| {
                    let Value::String(v) = &e.value;
                    v.capacity()
                })
                .sum::<usize>()
        );
    }
}

type Step = (Op, usize, usize, u64, i64, Vec<u8>);

#[test]
fn expiration_histories_match_model() {
    const SEED: u64 = 314159;
    let config = ProptestConfig {
        rng_seed: RngSeed::Fixed(SEED),
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        ..ProptestConfig::default()
    };
    let histories = histories();
    let history_count = Cell::new(0);
    let operation_count = Cell::new(0);
    let shortest = Cell::new(usize::MAX);
    let longest = Cell::new(0);
    TestRunner::new(config)
        .run(&histories, |steps| {
            let count = steps.len();
            check_history(steps, 0);
            history_count.set(history_count.get() + 1);
            operation_count.set(operation_count.get() + count);
            shortest.set(shortest.get().min(count));
            longest.set(longest.get().max(count));
            Ok(())
        })
        .unwrap();
    println!(
        "seed={SEED} histories={} operations={} history_length={}..={}",
        history_count.get(),
        operation_count.get(),
        shortest.get(),
        longest.get()
    );
}

fn histories() -> impl Strategy<Value = Vec<Step>> {
    vec(
        (
            operation(),
            0..4usize,
            0..4usize,
            0..12u64,
            any::<i64>(),
            prop_oneof![
                vec(any::<u8>(), 0..9),
                any::<i64>().prop_map(|n| n.to_string().into_bytes())
            ],
        ),
        1..=120,
    )
}

#[test]
fn memory_budget_histories_match_expiration_model() {
    const SEED: u64 = 9012026;
    const CASES: u32 = 5000;
    let config = ProptestConfig {
        cases: CASES,
        rng_seed: RngSeed::Fixed(SEED),
        source_file: Some(file!()),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        ..ProptestConfig::default()
    };
    let count = Cell::new(0);
    let operations = Cell::new(0);
    let oom = Cell::new(0);
    let expired = Cell::new(0);
    TestRunner::new(config)
        .run(&(0..81usize, histories()), |(budget, steps)| {
            count.set(count.get() + 1);
            operations.set(operations.get() + steps.len());
            let (rejected, pressure) = check_history(steps, budget);
            oom.set(oom.get() + rejected);
            expired.set(expired.get() + pressure);
            Ok(())
        })
        .unwrap();
    assert_eq!(count.get(), CASES);
    assert!(oom.get() > 0 && expired.get() > 0);
    println!(
        "seed={SEED} histories={} operations={} memory_rejections={} pressure_expirations={}",
        count.get(),
        operations.get(),
        oom.get(),
        expired.get()
    );
}

fn write_reply(applied: bool) -> Frame {
    if applied {
        Frame::SimpleString("OK".into())
    } else {
        Frame::Error("OOM command not allowed when used memory > 'maxmemory'.".into())
    }
}

fn command(store: &mut Store, args: impl IntoIterator<Item = Vec<u8>>) -> Frame {
    execute(
        Frame::Array(args.into_iter().map(Frame::BulkString).collect()),
        store,
    )
}

fn check_history(steps: Vec<Step>, budget: usize) -> (u64, u64) {
    use Op::*;
    let mut m = Model {
        budget,
        ..Model::default()
    };
    let mut s = Store::new();
    s.set_memory_limit(budget);
    let clock = s.manual_clock(0, 0);
    for (op, i, j, delta, amount, data) in steps {
        let key = KEYS[i];
        let batch = [key, KEYS[j], key];
        if !matches!(op, Advance | Rewind | Active) {
            m.touch(i);
        }
        if matches!(op, Delete | Exists | Mget | Mset) {
            m.touch(j);
        }
        let present = m.slots[i].is_some();
        match op {
            Advance => {
                m.now += delta * if j == 0 { 1000 } else { 1 };
                clock.store(m.now, Relaxed);
            }
            Rewind => {
                m.now = m.now.saturating_sub(delta * if j == 0 { 1000 } else { 1 });
                clock.store(m.now, Relaxed);
            }
            Active => {
                let mut due = Vec::new();
                let mut indexed = false;
                for (index, record) in m.slots.iter().enumerate() {
                    if let Some(deadline) = record.as_ref().and_then(|r| r.deadline) {
                        indexed = true;
                        if deadline <= m.now {
                            due.push((deadline, KEYS[index], index));
                        }
                    }
                }
                m.cycles += u64::from(indexed && j > 0);
                due.sort_unstable();
                let count = due.len().min(j);
                for (_, _, index) in due.into_iter().take(j) {
                    m.slots[index] = None;
                }
                m.active += count as u64;
                assert_eq!(s.expire_due(j), Ok(count));
            }
            Assign | Remove => {
                let expiry = if matches!(op, Remove) {
                    Expiry::Remove
                } else {
                    Expiry::After(delta)
                };
                if let Some(record) = &mut m.slots[i] {
                    if matches!(op, Remove) {
                        record.deadline = None;
                    } else if delta == 0 {
                        m.slots[i] = None;
                        m.immediate += 1;
                    } else {
                        record.deadline = Some(m.now + delta);
                    }
                }
                assert_eq!(s.set_expiry(key, expiry), Ok(m.lifetime(i)));
            }
            Set | Nx | Xx => {
                let mut args = vec![b"SET".to_vec(), key.to_vec(), data.clone()];
                match op {
                    Nx => args.push(b"NX".to_vec()),
                    Xx => args.push(b"XX".to_vec()),
                    _ => {}
                }
                let expected = if matches!(op, Set) || matches!(op, Xx) == present {
                    let applied = m.put(i, Record::new(data));
                    m.writes += u64::from(applied);
                    write_reply(applied)
                } else {
                    m.rejected += 1;
                    Frame::NullBulkString
                };
                assert_eq!(command(&mut s, args), expected);
            }
            SetEx | SetPx | SetExat | SetPxat | SetKeep => {
                let mut args = vec![b"SET".to_vec(), key.to_vec(), data.clone()];
                let applied = match j % 3 {
                    0 => true,
                    1 => {
                        args.push(b"NX".to_vec());
                        !present
                    }
                    _ => {
                        args.push(b"XX".to_vec());
                        present
                    }
                };
                let deadline = match op {
                    SetEx | SetPx => {
                        let duration = delta + 1;
                        let (option, multiplier) = if matches!(op, SetEx) {
                            (b"EX", 1000)
                        } else {
                            (b"PX", 1)
                        };
                        args.extend([option.to_vec(), duration.to_string().into_bytes()]);
                        Some(m.now + duration * multiplier)
                    }
                    SetExat | SetPxat => {
                        let (option, multiplier) = if matches!(op, SetExat) {
                            (b"EXAT", 1000)
                        } else {
                            (b"PXAT", 1)
                        };
                        let absolute =
                            ((m.now + delta * 350).saturating_sub(1100) / multiplier).max(1);
                        args.extend([option.to_vec(), absolute.to_string().into_bytes()]);
                        Some(absolute * multiplier)
                    }
                    SetKeep => {
                        args.push(b"KEEPTTL".to_vec());
                        m.slots[i].as_ref().and_then(|record| record.deadline)
                    }
                    _ => unreachable!(),
                };
                let expected = if applied {
                    let wrote = if deadline.is_some_and(|deadline| deadline <= m.now) {
                        m.slots[i] = None;
                        m.immediate += 1;
                        true
                    } else {
                        m.put(
                            i,
                            Record {
                                bytes: data,
                                deadline,
                            },
                        )
                    };
                    m.writes += u64::from(wrote);
                    write_reply(wrote)
                } else {
                    m.rejected += 1;
                    Frame::NullBulkString
                };
                assert_eq!(command(&mut s, args), expected);
            }
            Expire | Pexpire => {
                let duration = delta as i64 - 3;
                let seconds = matches!(op, Expire);
                let milliseconds = duration * if seconds { 1000 } else { 1 };
                let deadline = i128::from(m.now) + i128::from(milliseconds);
                let old = m.slots[i].as_ref().and_then(|record| record.deadline);
                let earlier = old.is_none_or(|d| deadline < i128::from(d));
                let later = old.is_some_and(|d| deadline > i128::from(d));
                let (options, condition) = match amount.rem_euclid(7) {
                    0 => (&[][..], true),
                    1 => (&[b"NX".as_slice()][..], old.is_none()),
                    2 => (&[b"XX".as_slice()][..], old.is_some()),
                    3 => (&[b"GT".as_slice()][..], later),
                    4 => (&[b"LT".as_slice()][..], earlier),
                    5 => (&[b"XX".as_slice(), b"GT"][..], later),
                    _ => (&[b"LT".as_slice(), b"XX"][..], old.is_some() && earlier),
                };
                let cmd = if seconds {
                    b"EXPIRE".as_slice()
                } else {
                    b"PEXPIRE"
                };
                let args = [
                    cmd.to_vec(),
                    key.to_vec(),
                    duration.to_string().into_bytes(),
                ]
                .into_iter()
                .chain(options.iter().map(|opt| opt.to_vec()));
                assert_eq!(
                    command(&mut s, args),
                    Frame::Integer(i64::from(present && condition))
                );
                if present && condition {
                    if milliseconds <= 0 {
                        m.slots[i] = None;
                        m.immediate += 1;
                    } else {
                        m.slots[i].as_mut().unwrap().deadline = Some(deadline.try_into().unwrap());
                    }
                }
            }
            Ttl | Pttl => {
                let seconds = matches!(op, Ttl);
                let expected = match m.lifetime(i) {
                    Lifetime::Missing => -2,
                    Lifetime::Persistent => -1,
                    Lifetime::Volatile { remaining_ms, .. } if seconds => {
                        ((remaining_ms + 500) / 1000) as i64
                    }
                    Lifetime::Volatile { remaining_ms, .. } => remaining_ms as i64,
                };
                let cmd = if seconds { b"TTL".as_slice() } else { b"PTTL" };
                assert_eq!(
                    command(&mut s, [cmd.to_vec(), key.to_vec()]),
                    Frame::Integer(expected)
                );
            }
            Persist => {
                let removed = m.slots[i]
                    .as_mut()
                    .and_then(|record| record.deadline.take())
                    .is_some();
                assert_eq!(
                    command(&mut s, [b"PERSIST".to_vec(), key.to_vec()]),
                    Frame::Integer(i64::from(removed))
                );
            }
            Get => {
                assert_eq!(
                    s.get(key).map(|Value::String(v)| v),
                    m.slots[i].as_ref().map(|r| &r.bytes)
                );
                assert_eq!(s.lifetime(key), Ok(m.lifetime(i)));
            }
            Mget => {
                for (value, index) in s.mget(&batch).into_iter().zip([i, j, i]) {
                    assert_eq!(
                        value.map(|Value::String(v)| v),
                        m.slots[index].as_ref().map(|r| &r.bytes)
                    );
                }
            }
            Mset => {
                let mut planned = m.slots.clone();
                let mut args = vec![b"MSET".to_vec()];
                for (index, value) in [i, j, i].into_iter().zip([vec![], vec![255], data]) {
                    args.extend([KEYS[index].to_vec(), value.clone()]);
                    planned[index] = Some(Record::new(value));
                }
                let applied = m.admit(planned);
                m.writes += if applied { 3 } else { 0 };
                assert_eq!(command(&mut s, args), write_reply(applied));
            }
            Delete => {
                let count = [i, j, i]
                    .into_iter()
                    .filter(|&n| m.slots[n].take().is_some())
                    .count();
                m.deleted += count as u64;
                assert_eq!(s.delete_many(&batch), count);
            }
            Exists => assert_eq!(
                s.exists(&batch),
                [i, j, i]
                    .into_iter()
                    .filter(|&n| m.slots[n].is_some())
                    .count()
            ),
            Append => {
                let mut planned = m.slots[i].clone().unwrap_or_else(|| Record::new(vec![]));
                planned.bytes.extend_from_slice(&data);
                let len = planned.bytes.len();
                let expected = if m.put(i, planned) {
                    m.writes += 1;
                    Ok(len)
                } else {
                    Err(StorageError::OutOfMemory)
                };
                assert_eq!(s.append(key.to_vec(), data), expected);
            }
            Add | Subtract => {
                let subtract = matches!(op, Subtract);
                let expected = m.slots[i]
                    .as_ref()
                    .map_or(Ok(0), |r| integer(&r.bytes))
                    .and_then(|n| {
                        let delta = i128::from(amount);
                        i64::try_from(i128::from(n) + if subtract { -delta } else { delta })
                            .map_err(|_| StorageError::IntegerOverflow)
                    });
                let result = if subtract {
                    s.decr_by(key.to_vec(), amount)
                } else {
                    s.incr_by(key.to_vec(), amount)
                };
                let expected = match expected {
                    Ok(n) => {
                        let deadline = m.slots[i].as_ref().and_then(|entry| entry.deadline);
                        if m.put(
                            i,
                            Record {
                                bytes: n.to_string().into_bytes(),
                                deadline,
                            },
                        ) {
                            m.writes += 1;
                            Ok(n)
                        } else {
                            Err(StorageError::OutOfMemory)
                        }
                    }
                    Err(error) => {
                        m.failures += 1;
                        Err(error)
                    }
                };
                assert_eq!(result, expected);
            }
        }
        m.check(&s);
    }
    (m.oom, m.pressure)
}
