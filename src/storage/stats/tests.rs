use super::*;
use crate::storage::StorageError;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed};

// Test-only full-map scan. Read the stored allocations directly, without any
// production measurement or delta helpers.
fn check_scan(store: &Store) -> StorageStats {
    let s = store.stats();
    let (mut key_len, mut value_len, mut key_cap, mut value_cap) = (0, 0, 0, 0);
    for (key, entry) in &store.entries {
        let Value::String(value) = &entry.value;
        key_len += key.len();
        value_len += value.len();
        key_cap += key.capacity();
        value_cap += value.capacity();
    }
    assert_eq!(s.key_count, store.len());
    assert_eq!(s.map_capacity, store.entries.capacity());
    assert!(s.map_capacity >= s.key_count);
    assert_eq!((s.key_bytes, s.value_bytes), (key_len, value_len));
    assert_eq!(
        (s.key_capacity_bytes, s.value_capacity_bytes),
        (key_cap, value_cap)
    );
    assert!(s.key_bytes <= s.key_capacity_bytes);
    assert!(s.value_bytes <= s.value_capacity_bytes);
    assert_eq!(s.dataset_bytes(), key_len + value_len);
    assert_eq!(s.buffer_capacity_bytes(), key_cap + value_cap);
    assert!(s.dataset_bytes() <= s.buffer_capacity_bytes());
    assert_eq!(
        s.spare_capacity_bytes(),
        (key_cap - key_len) + (value_cap - value_len)
    );
    assert!(s.peak_dataset_bytes >= s.dataset_bytes());
    if store.is_empty() {
        assert_eq!(s.dataset_bytes(), 0);
        assert_eq!(s.buffer_capacity_bytes(), 0);
    }
    s
}

fn padded(bytes: &[u8], extra: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(bytes.len() + extra);
    v.extend_from_slice(bytes);
    v
}

#[test]
fn scans_match_after_table_growth_overwrites_deletes_and_reinsertion() {
    let mut store = Store::new();
    for round in 0..3 {
        for i in 0..4096u32 {
            let key = padded(&i.to_be_bytes(), round * 32);
            let bytes = padded(&i.to_le_bytes(), i as usize % 23);
            store.set(key, Value::String(bytes));
        }
        assert_eq!(check_scan(&store).key_count, 4096);
    }
    for i in (0..4096u32).step_by(2) {
        store.delete(&i.to_be_bytes());
    }
    assert_eq!(check_scan(&store).key_count, 2048);
    for i in (0..4096u32).step_by(2) {
        store
            .append(i.to_be_bytes().to_vec(), vec![0xff; 9])
            .unwrap();
    }
    let s = check_scan(&store);
    assert_eq!(s.successful_writes, 3 * 4096 + 2048);
    assert_eq!(s.successful_deletions, 2048);
    store.clear();
    assert_eq!(check_scan(&store).successful_deletions, 2048 + 4096);
}

#[test]
fn large_buffers_repeatedly_grow_shrink_and_leave_the_store() {
    let mut store = Store::new();
    let key = vec![0xff; 64 * 1024];
    for _ in 0..8 {
        store.set(key.clone(), Value::String(vec![0; 1024 * 1024]));
        check_scan(&store);
        store.append(key.clone(), vec![0xff; 1024 * 1024]).unwrap();
        check_scan(&store);
        let old = store.set(key.clone(), Value::String(vec![1]));
        assert_eq!(check_scan(&store).value_bytes, 1);
        drop(old);
    }
    let removed = store.delete(&key);
    assert_eq!(
        check_scan(&store).peak_dataset_bytes,
        key.len() + 2 * 1024 * 1024
    );
    assert_eq!(removed, Some(Value::String(vec![1])));
}

#[test]
fn saturated_events_do_not_saturate_live_totals() {
    let mut store = Store::new();
    store.accounting = Accounting {
        writes: u64::MAX,
        deletions: u64::MAX - 1,
        rejected: u64::MAX,
        failed: u64::MAX,
        ..Accounting::default()
    };
    store.set(vec![], Value::String(vec![255]));
    store.set(vec![0], Value::String(vec![]));
    assert!(!store.set_if_absent(vec![], Value::String(vec![])));
    assert_eq!(store.incr(vec![]), Err(StorageError::InvalidInteger));
    assert_eq!(check_scan(&store).dataset_bytes(), 2);
    store.clear();
    let s = check_scan(&store);
    assert_eq!(s.successful_writes, u64::MAX);
    assert_eq!(s.successful_deletions, u64::MAX);
    assert_eq!(s.rejected_conditional_writes, u64::MAX);
    assert_eq!(s.failed_mutations, u64::MAX);
    assert_eq!(s.peak_dataset_bytes, 2);
}

// Four distinct binary keys make hits common. Each use gets fresh spare space.
const KEYS: [&[u8]; 4] = [b"", b"k", b"k\0", b"\xff\r\n"];

#[derive(Debug)]
struct Input {
    index: usize,
    key_spare: usize,
    bytes: Vec<u8>,
    value_spare: usize,
}

impl Input {
    fn buffers(&self) -> (Vec<u8>, Vec<u8>) {
        (
            padded(KEYS[self.index], self.key_spare),
            padded(&self.bytes, self.value_spare),
        )
    }
}

#[derive(Debug)]
enum Action {
    Set(Input),
    Nx(Input),
    Xx(Input),
    Batch(Vec<Input>),
    Delete(usize),
    DeleteMany(Vec<usize>),
    Counter(usize, usize, Arithmetic),
    Append(Input),
    Read,
    Clear,
}

#[derive(Debug)]
enum Arithmetic {
    Incr,
    Decr,
    Add(i64),
    Sub(i64),
}

fn number() -> impl Strategy<Value = i64> {
    prop_oneof![Just(i64::MIN), Just(i64::MAX), -12i64..=12, any::<i64>()]
}

fn input() -> impl Strategy<Value = Input> {
    let bytes = prop_oneof![
        vec(any::<u8>(), 0..=64),
        number().prop_map(|n| n.to_string().into_bytes()),
        Just(vec![]),
    ];
    (0..KEYS.len(), 0..=64usize, bytes, 0..=96usize).prop_map(
        |(index, key_spare, bytes, value_spare)| Input {
            index,
            key_spare,
            bytes,
            value_spare,
        },
    )
}

fn action() -> impl Strategy<Value = Action> {
    let arithmetic = prop_oneof![
        Just(()).prop_map(|_| Arithmetic::Incr),
        Just(()).prop_map(|_| Arithmetic::Decr),
        number().prop_map(Arithmetic::Add),
        number().prop_map(Arithmetic::Sub),
    ];
    prop_oneof![
        4 => input().prop_map(Action::Set),
        3 => input().prop_map(Action::Nx),
        3 => input().prop_map(Action::Xx),
        3 => vec(input(), 0..=5).prop_map(Action::Batch),
        2 => (0..KEYS.len()).prop_map(Action::Delete),
        2 => vec(0..KEYS.len(), 0..=8).prop_map(Action::DeleteMany),
        7 => (0..KEYS.len(), 0..=64usize, arithmetic)
            .prop_map(|(i, spare, op)| Action::Counter(i, spare, op)),
        4 => input().prop_map(Action::Append),
        2 => Just(()).prop_map(|_| Action::Read),
        1 => Just(()).prop_map(|_| Action::Clear),
    ]
}

// Independent logical model indexed by the fixed key pool. It never uses the
// store's result to decide which events to count or how to change its values.
#[derive(Default)]
struct Model {
    data: [Option<Vec<u8>>; KEYS.len()],
    peak: usize,
    writes: u64,
    deletions: u64,
    rejected: u64,
    failed: u64,
}

fn counter_result(current: Option<&[u8]>, op: &Arithmetic) -> Result<i64, StorageError> {
    let n = match current {
        None => 0,
        Some(bytes) => std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.parse::<i128>().ok())
            .and_then(|n| i64::try_from(n).ok())
            .filter(|n| n.to_string().as_bytes() == bytes)
            .ok_or(StorageError::InvalidInteger)?,
    };
    let delta = match op {
        Arithmetic::Incr => 1,
        Arithmetic::Decr => -1,
        Arithmetic::Add(n) => i128::from(*n),
        Arithmetic::Sub(n) => -i128::from(*n),
    };
    i64::try_from(i128::from(n) + delta).map_err(|_| StorageError::IntegerOverflow)
}

impl Model {
    fn apply(&mut self, store: &mut Store, action: Action) {
        match action {
            Action::Set(input) => {
                let (key, bytes) = input.buffers();
                let old = self.data[input.index].replace(input.bytes);
                assert_eq!(store.set(key, Value::String(bytes)), old.map(Value::String));
                self.writes += 1;
            }
            Action::Nx(input) => self.conditional(store, input, false),
            Action::Xx(input) => self.conditional(store, input, true),
            Action::Batch(inputs) => {
                let mut batch = Vec::new();
                for input in inputs {
                    let (key, bytes) = input.buffers();
                    batch.push((key, Value::String(bytes)));
                    self.data[input.index] = Some(input.bytes);
                    self.writes += 1;
                }
                store.mset(batch);
            }
            Action::Delete(i) => {
                let old = self.data[i].take();
                self.deletions += u64::from(old.is_some());
                assert_eq!(store.delete(KEYS[i]), old.map(Value::String));
            }
            Action::DeleteMany(indices) => {
                let keys: Vec<_> = indices.iter().map(|&i| KEYS[i]).collect();
                let mut count = 0;
                for (i, value) in self.data.iter_mut().enumerate() {
                    if indices.contains(&i) && value.take().is_some() {
                        count += 1;
                    }
                }
                assert_eq!(store.delete_many(&keys), count);
                self.deletions += count as u64;
            }
            Action::Counter(i, spare, op) => {
                let key = padded(KEYS[i], spare);
                let expected = counter_result(self.data[i].as_deref(), &op);
                let actual = match op {
                    Arithmetic::Incr => store.incr(key),
                    Arithmetic::Decr => store.decr(key),
                    Arithmetic::Add(n) => store.incr_by(key, n),
                    Arithmetic::Sub(n) => store.decr_by(key, n),
                };
                assert_eq!(actual, expected);
                match expected {
                    Ok(n) => {
                        self.data[i] = Some(n.to_string().into_bytes());
                        self.writes += 1;
                    }
                    Err(_) => self.failed += 1,
                }
            }
            Action::Append(input) => {
                let (key, suffix) = input.buffers();
                let bytes = self.data[input.index].get_or_insert_default();
                bytes.extend(input.bytes);
                assert_eq!(store.append(key, suffix), Ok(bytes.len()));
                self.writes += 1;
            }
            Action::Read => {
                let before = store.stats();
                assert_eq!(store.exists(&KEYS), self.data.iter().flatten().count());
                for (i, value) in store.mget(&KEYS).into_iter().enumerate() {
                    assert_eq!(value.map(|Value::String(v)| v), self.data[i].as_ref());
                }
                for (i, key) in KEYS.iter().enumerate() {
                    assert_eq!(store.strlen(key), self.data[i].as_ref().map_or(0, Vec::len));
                }
                assert_eq!(before, store.stats());
            }
            Action::Clear => {
                self.deletions += self.data.iter().flatten().count() as u64;
                self.data.fill(None);
                store.clear();
            }
        }
    }

    fn conditional(&mut self, store: &mut Store, input: Input, xx: bool) {
        let (key, bytes) = input.buffers();
        let expected = self.data[input.index].is_some() == xx;
        let applied = if xx {
            store.set_if_present(key, Value::String(bytes))
        } else {
            store.set_if_absent(key, Value::String(bytes))
        };
        assert_eq!(applied, expected);
        if expected {
            self.data[input.index] = Some(input.bytes);
            self.writes += 1;
        } else {
            self.rejected += 1;
        }
    }

    fn compare(&mut self, store: &mut Store) {
        let s = check_scan(store);
        let mut logical = 0;
        for (key, value) in KEYS.iter().zip(&self.data) {
            let actual = store.get(key).map(|Value::String(v)| v);
            assert_eq!(actual, value.as_ref());
            if let Some(bytes) = value {
                logical += key.len() + bytes.len();
            }
        }
        self.peak = self.peak.max(logical);
        assert_eq!(s.key_count, self.data.iter().flatten().count());
        assert_eq!(s.dataset_bytes(), logical);
        assert_eq!(s.peak_dataset_bytes, self.peak);
        assert_eq!(s.successful_writes, self.writes);
        assert_eq!(s.successful_deletions, self.deletions);
        assert_eq!(s.rejected_conditional_writes, self.rejected);
        assert_eq!(s.failed_mutations, self.failed);
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        rng_seed: RngSeed::Fixed(314159),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        ..ProptestConfig::default()
    })]

    #[test]
    fn mixed_history_matches_scans_and_events(steps in vec(action(), 1..=64)) {
        let mut store = Store::new();
        let mut model = Model::default();
        for step in steps {
            model.apply(&mut store, step);
            model.compare(&mut store);
        }
    }

    #[test]
    fn repeated_binary_keys_keep_the_first_allocation(
        key in vec(any::<u8>(), 0..=128),
        first_extra in 0usize..=64,
        changes in vec((vec(any::<u8>(), 0..=128), 0usize..=64), 1..=12),
    ) {
        let mut store = Store::new();
        let first = padded(&key, first_extra);
        let retained = first.capacity();
        store.set(first, Value::String(Vec::new()));
        let mut peak = key.len();
        check_scan(&store);
        for (i, (bytes, extra)) in changes.into_iter().enumerate() {
            let candidate = padded(&key, retained + 1 + extra);
            let payload = padded(&bytes, extra);
            store.set(candidate, Value::String(payload));
            peak = peak.max(key.len() + bytes.len());
            let s = check_scan(&store);
            prop_assert_eq!(s.key_capacity_bytes, retained);
            prop_assert_eq!(s.successful_writes, i as u64 + 2);
            prop_assert_eq!(s.peak_dataset_bytes, peak);
        }
        let removed = store.delete(&key);
        let end = check_scan(&store);
        prop_assert!(removed.is_some());
        prop_assert_eq!(end.successful_deletions, 1);
        prop_assert_eq!(end.peak_dataset_bytes, peak);
    }
}
