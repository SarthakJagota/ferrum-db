use ferrumdb::storage::{StorageError, Store, Value};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed};

fn config() -> ProptestConfig {
    ProptestConfig {
        rng_seed: RngSeed::Fixed(314159),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        ..ProptestConfig::default()
    }
}

fn key() -> impl Strategy<Value = Vec<u8>> {
    vec(any::<u8>(), 0..=32)
}

fn payload() -> impl Strategy<Value = Vec<u8>> {
    vec(any::<u8>(), 0..=256)
}

// Reuse a small pool so hits, overwrites and repeated deletes are common.
const KEY_COUNT: usize = 4;

fn number() -> impl Strategy<Value = i64> {
    prop_oneof![
        2 => Just(i64::MIN),
        2 => Just(i64::MAX),
        3 => -3i64..=3,
        5 => any::<i64>(),
    ]
}

fn mixed_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![payload(), number().prop_map(|n| n.to_string().into_bytes())]
}

fn indices() -> impl Strategy<Value = Vec<usize>> {
    vec(0..KEY_COUNT, 0..=8)
}

fn pairs() -> impl Strategy<Value = Vec<(usize, Vec<u8>)>> {
    vec((0..KEY_COUNT, mixed_bytes()), 0..=6)
}

fn select<'a>(keys: &'a [Vec<u8>], indices: &[usize]) -> Vec<&'a [u8]> {
    indices.iter().map(|&i| keys[i].as_slice()).collect()
}

// Accept a number only if its decimal round trip reproduces every input byte.
// Use a wider calculation so neither direction needs production checked math.
fn reference_number(
    value: Option<&Value>,
    amount: i64,
    subtract: bool,
) -> Result<i64, StorageError> {
    let current = match value {
        None => 0,
        Some(Value::String(bytes)) => std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.parse::<i128>().ok())
            .and_then(|n| i64::try_from(n).ok())
            .filter(|n| n.to_string().as_bytes() == bytes)
            .ok_or(StorageError::InvalidInteger)?,
    };
    let delta = i128::from(amount);
    let result = i128::from(current) + if subtract { -delta } else { delta };
    i64::try_from(result).map_err(|_| StorageError::IntegerOverflow)
}

#[derive(Debug)]
enum Operation {
    Set(usize, Vec<u8>),
    Get(usize),
    Delete(usize),
    Contains(usize),
    Clear,
    Conditional(usize, Vec<u8>, bool),
    Mset(Vec<(usize, Vec<u8>)>),
    Mget(Vec<usize>),
    DeleteMany(Vec<usize>),
    Exists(Vec<usize>),
    Adjust(usize, i64, bool),
    Append(usize, Vec<u8>),
    Strlen(usize),
}

fn operation() -> impl Strategy<Value = Operation> {
    let batch = prop_oneof![
        pairs().prop_map(Operation::Mset),
        indices().prop_map(Operation::Mget),
        indices().prop_map(Operation::DeleteMany),
        indices().prop_map(Operation::Exists),
    ];
    prop_oneof![
        5 => (0..KEY_COUNT, mixed_bytes()).prop_map(|(i, bytes)| Operation::Set(i, bytes)),
        2 => (0..KEY_COUNT).prop_map(Operation::Get),
        3 => (0..KEY_COUNT).prop_map(Operation::Delete),
        2 => (0..KEY_COUNT).prop_map(Operation::Contains),
        1 => Just(()).prop_map(|_| Operation::Clear),
        5 => (0..KEY_COUNT, mixed_bytes(), any::<bool>())
            .prop_map(|(i, bytes, xx)| Operation::Conditional(i, bytes, xx)),
        8 => batch,
        6 => (0..KEY_COUNT, number(), any::<bool>())
            .prop_map(|(i, n, sub)| Operation::Adjust(i, n, sub)),
        4 => (0..KEY_COUNT, mixed_bytes()).prop_map(|(i, bytes)| Operation::Append(i, bytes)),
        2 => (0..KEY_COUNT).prop_map(Operation::Strlen),
    ]
}

// The reference model searches by exact bytes and never hashes a key.
fn lookup<'a>(model: &'a [(&[u8], Value)], key: &[u8]) -> Option<&'a Value> {
    model
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, value)| value)
}

fn remove(model: &mut Vec<(&[u8], Value)>, key: &[u8]) -> Option<Value> {
    let index = model.iter().position(|(k, _)| *k == key)?;
    Some(model.swap_remove(index).1)
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn binary_round_trip(k in key(), bytes in payload()) {
        let mut store = Store::new();
        let expected = Value::String(bytes.clone());
        prop_assert_eq!(store.set(k.clone(), Value::String(bytes)), None);
        prop_assert_eq!(store.get(&k), Some(&expected));
        prop_assert!(store.contains_key(&k));
        prop_assert_eq!(store.len(), 1);
    }

    #[test]
    fn last_write_wins_without_adding_keys(k in key(), values in vec(payload(), 2..=8)) {
        let mut store = Store::new();
        let mut previous = None;
        for bytes in values {
            let old = store.set(k.clone(), Value::String(bytes.clone()));
            prop_assert_eq!(old, previous);
            previous = Some(Value::String(bytes));
            prop_assert_eq!(store.get(&k), previous.as_ref());
            prop_assert_eq!(store.len(), 1);
        }
    }

    #[test]
    fn deletion_returns_the_value_only_once(k in key(), bytes in payload()) {
        let mut store = Store::new();
        store.set(k.clone(), Value::String(bytes.clone()));
        prop_assert_eq!(store.delete(&k), Some(Value::String(bytes)));
        prop_assert_eq!(store.get(&k), None);
        prop_assert_eq!(store.delete(&k), None);
        prop_assert!(!store.contains_key(&k));
        prop_assert!(store.is_empty());
    }

    #[test]
    fn changes_leave_a_distinct_key_intact(k in key(), a in payload(), b in payload()) {
        let mut other = k.clone();
        other.push(0);
        let mut store = Store::new();
        store.set(other.clone(), Value::String(b.clone()));
        store.set(k.clone(), Value::String(Vec::new()));
        store.set(k.clone(), Value::String(a));
        let expected = Value::String(b);
        prop_assert_eq!(store.get(&other), Some(&expected));
        prop_assert_eq!(store.len(), 2);
        store.delete(&k);
        prop_assert_eq!(store.get(&other), Some(&expected));
        prop_assert_eq!(store.len(), 1);
    }

    #[test]
    fn clear_removes_all_keys(pairs in vec((key(), payload()), 0..=12)) {
        let mut store = Store::new();
        for (k, bytes) in &pairs {
            store.set(k.clone(), Value::String(bytes.clone()));
        }
        store.clear();
        prop_assert!(store.is_empty());
        prop_assert_eq!(store.len(), 0);
        for (k, _) in pairs {
            prop_assert_eq!(store.get(&k), None);
        }
    }

    #[test]
    fn conditional_writes_depend_on_prior_membership(
        key in key(), original in proptest::option::of(payload()),
        next in payload(), xx in any::<bool>(),
    ) {
        let mut store = Store::new();
        let original = original.map(Value::String);
        if let Some(Value::String(bytes)) = &original {
            store.set(key.clone(), Value::String(bytes.clone()));
        }
        let should_write = original.is_some() == xx;
        let input = Value::String(next.clone());
        let applied = if xx {
            store.set_if_present(key.clone(), input)
        } else {
            store.set_if_absent(key.clone(), input)
        };
        prop_assert_eq!(applied, should_write);
        let expected = if should_write { Some(Value::String(next)) } else { original };
        prop_assert_eq!(store.get(&key), expected.as_ref());
        prop_assert_eq!(store.len(), usize::from(expected.is_some()));
    }

    #[test]
    fn batches_match_ordered_single_writes_and_reads(
        keys in vec(key(), KEY_COUNT), writes in pairs(), reads in indices(),
    ) {
        let mut store = Store::new();
        let mut singles = Store::new();
        let mut batch = Vec::new();
        for (i, bytes) in writes {
            singles.set(keys[i].clone(), Value::String(bytes.clone()));
            batch.push((keys[i].clone(), Value::String(bytes)));
        }
        store.mset(batch);
        prop_assert_eq!(store.len(), singles.len());
        for k in &keys {
            prop_assert_eq!(store.get(k), singles.get(k));
        }
        let actual = store.mget(&select(&keys, &reads));
        for (value, &i) in actual.into_iter().zip(&reads) {
            prop_assert_eq!(value, singles.get(&keys[i]));
        }
    }

    #[test]
    fn existence_counts_occurrences_but_deletion_counts_distinct_hits(
        keys in vec(key(), KEY_COUNT), inserted in indices(), requests in indices(),
    ) {
        let mut store = Store::new();
        let present = select(&keys, &inserted);
        for k in &present {
            store.set(k.to_vec(), Value::String(Vec::new()));
        }
        let batch = select(&keys, &requests);
        let mut hits: Vec<_> = batch.iter().copied().filter(|k| present.contains(k)).collect();
        prop_assert_eq!(store.exists(&batch), hits.len());
        hits.sort_unstable();
        hits.dedup();
        let before = store.len();
        prop_assert_eq!(store.delete_many(&batch), hits.len());
        prop_assert_eq!(store.len(), before - hits.len());
        prop_assert_eq!(store.exists(&batch), 0);
    }

    #[test]
    fn appended_bytes_and_length_match_concatenation(
        k in key(), parts in vec(payload(), 1..=8),
    ) {
        let mut store = Store::new();
        let expected = parts.concat();
        let mut len = 0;
        for part in parts {
            len += part.len();
            prop_assert_eq!(store.append(k.clone(), part), Ok(len));
            prop_assert_eq!(store.strlen(&k), len);
        }
        prop_assert_eq!(store.get(&k), Some(&Value::String(expected)));
    }

    #[test]
    fn signed_arithmetic_matches_wider_calculation(
        initial in proptest::option::of(number()), amount in number(), subtract in any::<bool>(),
    ) {
        let mut store = Store::new();
        let original = initial.map(|n| Value::String(n.to_string().into_bytes()));
        if let Some(n) = initial {
            store.set(vec![], Value::String(n.to_string().into_bytes()));
        }
        let expected = reference_number(original.as_ref(), amount, subtract);
        let actual = if subtract {
            store.decr_by(vec![], amount)
        } else {
            store.incr_by(vec![], amount)
        };
        prop_assert_eq!(&actual, &expected);
        let after = match expected {
            Ok(n) => Some(Value::String(n.to_string().into_bytes())),
            Err(_) => original,
        };
        prop_assert_eq!(store.get(b""), after.as_ref());
        prop_assert_eq!(store.len(), usize::from(after.is_some()));
    }

    #[test]
    fn increment_zero_accepts_only_canonical_bytes(bytes in mixed_bytes()) {
        let mut store = Store::new();
        store.set(vec![], Value::String(bytes.clone()));
        let original = Value::String(bytes);
        let expected = reference_number(Some(&original), 0, false);
        prop_assert_eq!(store.incr_by(vec![], 0), expected);
        prop_assert_eq!(store.get(b""), Some(&original));
    }

    #[test]
    fn operations_match_linear_model(
        keys in vec(key(), KEY_COUNT),
        operations in vec(operation(), 1..=48),
    ) {
        let mut store = Store::new();
        let mut model: Vec<(&[u8], Value)> = Vec::new();
        for (step, op) in operations.into_iter().enumerate() {
            match op {
                Operation::Set(i, bytes) => {
                    let old = remove(&mut model, &keys[i]);
                    let actual = store.set(keys[i].clone(), Value::String(bytes.clone()));
                    prop_assert_eq!(actual, old, "set at step {}", step);
                    model.push((&keys[i], Value::String(bytes)));
                }
                Operation::Get(i) => {
                    let expected = lookup(&model, &keys[i]);
                    prop_assert_eq!(store.get(&keys[i]), expected, "get at step {}", step);
                }
                Operation::Delete(i) => {
                    let expected = remove(&mut model, &keys[i]);
                    prop_assert_eq!(store.delete(&keys[i]), expected, "delete at step {}", step);
                }
                Operation::Contains(i) => {
                    let expected = lookup(&model, &keys[i]).is_some();
                    prop_assert_eq!(store.contains_key(&keys[i]), expected, "contains at step {}", step);
                }
                Operation::Clear => {
                    store.clear();
                    model.clear();
                }
                Operation::Conditional(i, bytes, xx) => {
                    let expected = lookup(&model, &keys[i]).is_some() == xx;
                    let value = Value::String(bytes.clone());
                    let applied = if xx {
                        store.set_if_present(keys[i].clone(), value)
                    } else {
                        store.set_if_absent(keys[i].clone(), value)
                    };
                    prop_assert_eq!(applied, expected, "conditional at step {}", step);
                    if expected {
                        remove(&mut model, &keys[i]);
                        model.push((&keys[i], Value::String(bytes)));
                    }
                }
                Operation::Mset(pairs) => {
                    let mut batch = Vec::new();
                    for (i, bytes) in pairs {
                        batch.push((keys[i].clone(), Value::String(bytes.clone())));
                        remove(&mut model, &keys[i]);
                        model.push((&keys[i], Value::String(bytes)));
                    }
                    store.mset(batch);
                }
                Operation::Mget(indices) => {
                    let batch = select(&keys, &indices);
                    let expected: Vec<_> = batch.iter().map(|k| lookup(&model, k)).collect();
                    prop_assert_eq!(store.mget(&batch), expected, "mget at step {}", step);
                }
                Operation::DeleteMany(indices) => {
                    let batch = select(&keys, &indices);
                    let before = model.len();
                    model.retain(|(k, _)| !batch.contains(k));
                    prop_assert_eq!(store.delete_many(&batch), before - model.len());
                }
                Operation::Exists(indices) => {
                    let batch = select(&keys, &indices);
                    let count = batch.iter().filter(|k| lookup(&model, k).is_some()).count();
                    prop_assert_eq!(store.exists(&batch), count);
                }
                Operation::Adjust(i, amount, subtract) => {
                    let expected = reference_number(lookup(&model, &keys[i]), amount, subtract);
                    let actual = if subtract {
                        store.decr_by(keys[i].clone(), amount)
                    } else {
                        store.incr_by(keys[i].clone(), amount)
                    };
                    if let Ok(n) = &expected {
                        remove(&mut model, &keys[i]);
                        model.push((&keys[i], Value::String(n.to_string().into_bytes())));
                    }
                    prop_assert_eq!(actual, expected, "arithmetic at step {}", step);
                }
                Operation::Append(i, suffix) => {
                    let prefix = match remove(&mut model, &keys[i]) {
                        Some(Value::String(bytes)) => bytes,
                        None => Vec::new(),
                    };
                    let joined = [prefix.as_slice(), &suffix].concat();
                    prop_assert_eq!(store.append(keys[i].clone(), suffix), Ok(joined.len()));
                    model.push((&keys[i], Value::String(joined)));
                }
                Operation::Strlen(i) => {
                    let expected = lookup(&model, &keys[i]).map_or(0, |Value::String(v)| v.len());
                    prop_assert_eq!(store.strlen(&keys[i]), expected);
                }
            }

            // Every possible key plus the count also detects unexpected extra entries.
            prop_assert_eq!(store.len(), model.len(), "length at step {}", step);
            prop_assert_eq!(store.is_empty(), model.is_empty(), "empty at step {}", step);
            for key in &keys {
                let expected = lookup(&model, key);
                prop_assert_eq!(store.get(key), expected, "value at step {} for {:?}", step, key);
                prop_assert_eq!(
                    store.contains_key(key), expected.is_some(),
                    "membership at step {} for {:?}", step, key
                );
            }
        }
    }
}
