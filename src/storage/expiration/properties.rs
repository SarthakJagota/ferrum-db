//! An independent four-slot model. Advancing time does not touch any slot.
use super::*;
use crate::command::execute;
use crate::protocol::Frame;
use crate::storage::{StorageError, Value};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed};
use std::sync::atomic::Ordering::Relaxed;

const KEYS: [&[u8]; 4] = [b"", b"counter", b"\0", b"\xff\0"];

#[derive(Debug)]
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
    peak: usize,
}

#[derive(Debug, Clone, Copy)]
enum Op {
    Set,
    SetAfter,
    SetAt,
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
    Advance,
    Active,
}

fn operation() -> impl Strategy<Value = Op> {
    use Op::*;
    proptest::sample::select(vec![
        Set, SetAfter, SetAt, SetKeep, Nx, Xx, Get, Delete, Exists, Mget, Mset, Append, Add,
        Subtract, Assign, Assign, Assign, Remove, Advance, Advance, Active, Active,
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
        assert_eq!(stats.expired_keys, self.lazy + self.immediate + self.active);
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

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: RngSeed::Fixed(314159),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource("proptest-regressions"))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn expiration_histories_match_model(steps in vec((
        operation(), 0..4usize, 0..4usize, 0..12u64, any::<i64>(),
        prop_oneof![vec(any::<u8>(), 0..9), any::<i64>().prop_map(|n| n.to_string().into_bytes())]
    ), 1..=80)) {
        use Op::*;
        let mut m = Model::default();
        let mut s = Store::new();
        let clock = s.manual_clock(0, 0);
        for (op, i, j, delta, amount, data) in steps {
            let key = KEYS[i];
            let batch = [key, KEYS[j], key];
            if !matches!(op, Advance | Active) { m.touch(i); }
            if matches!(op, Delete | Exists | Mget | Mset) { m.touch(j); }
            let present = m.slots[i].is_some();
            match op {
                Advance => {
                    m.now += delta;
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
                    let expiry = if matches!(op, Remove) { Expiry::Remove } else { Expiry::After(delta) };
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
                    let value = Value::String(data.clone());
                    match op {
                        Set => assert_eq!(s.set(key.to_vec(), value), m.slots[i].take().map(|r| Value::String(r.bytes))),
                        Nx => assert_eq!(s.set_if_absent(key.to_vec(), value), !present),
                        Xx => assert_eq!(s.set_if_present(key.to_vec(), value), present),
                        _ => unreachable!(),
                    }
                    if matches!(op, Set) || matches!(op, Xx) == present {
                        m.slots[i] = Some(Record::new(data));
                    }
                }
                SetAfter | SetAt | SetKeep => {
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
                        SetAfter => {
                            let duration = delta + 1;
                            args.extend([b"PX".to_vec(), duration.to_string().into_bytes()]);
                            Some(m.now + duration)
                        }
                        SetAt => {
                            let absolute = (m.now + delta).saturating_sub(5).max(1);
                            args.extend([b"PXAT".to_vec(), absolute.to_string().into_bytes()]);
                            Some(absolute)
                        }
                        SetKeep => {
                            args.push(b"KEEPTTL".to_vec());
                            m.slots[i].as_ref().and_then(|record| record.deadline)
                        }
                        _ => unreachable!(),
                    };
                    if applied {
                        if deadline.is_some_and(|deadline| deadline <= m.now) {
                            m.slots[i] = None;
                            m.immediate += 1;
                        } else {
                            m.slots[i] = Some(Record { bytes: data, deadline });
                        }
                    }
                    let reply = execute(Frame::Array(args.into_iter().map(Frame::BulkString).collect()), &mut s);
                    assert_eq!(reply, if applied { Frame::SimpleString("OK".into()) } else { Frame::NullBulkString });
                }
                Get => {
                    assert_eq!(s.get(key).map(|Value::String(v)| v), m.slots[i].as_ref().map(|r| &r.bytes));
                    assert_eq!(s.lifetime(key), Ok(m.lifetime(i)));
                }
                Mget => {
                    for (value, index) in s.mget(&batch).into_iter().zip([i,j,i]) {
                        assert_eq!(value.map(|Value::String(v)| v), m.slots[index].as_ref().map(|r| &r.bytes));
                    }
                }
                Mset => {
                    let pairs = [i,j,i].into_iter().zip([vec![], vec![255], data]).map(|(index, v)| {
                        m.slots[index] = Some(Record::new(v.clone()));
                        (KEYS[index].to_vec(), Value::String(v))
                    }).collect();
                    s.mset(pairs);
                }
                Delete => {
                    let count = [i,j,i].into_iter().filter(|&n| m.slots[n].take().is_some()).count();
                    m.deleted += count as u64;
                    assert_eq!(s.delete_many(&batch), count);
                }
                Exists => assert_eq!(s.exists(&batch), [i,j,i].into_iter().filter(|&n| m.slots[n].is_some()).count()),
                Append => {
                    let r = m.slots[i].get_or_insert_with(|| Record::new(vec![]));
                    r.bytes.extend_from_slice(&data);
                    assert_eq!(s.append(key.to_vec(), data), Ok(r.bytes.len()));
                }
                Add | Subtract => {
                    let subtract = matches!(op, Subtract);
                    let expected = m.slots[i].as_ref().map_or(Ok(0), |r| integer(&r.bytes)).and_then(|n| {
                        let delta = i128::from(amount);
                        i64::try_from(i128::from(n) + if subtract { -delta } else { delta }).map_err(|_| StorageError::IntegerOverflow)
                    });
                    let result = if subtract { s.decr_by(key.to_vec(), amount) } else { s.incr_by(key.to_vec(), amount) };
                    assert_eq!(result, expected);
                    if let Ok(n) = expected {
                        m.slots[i].get_or_insert_with(|| Record::new(vec![])).bytes = n.to_string().into_bytes();
                    }
                }
            }
            m.check(&s);
        }
    }
}
