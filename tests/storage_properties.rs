use ferrumdb::storage::{Store, Value};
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

#[derive(Debug)]
enum Operation {
    Set(usize, Vec<u8>),
    Get(usize),
    Delete(usize),
    Contains(usize),
    Clear,
}

fn operation() -> impl Strategy<Value = Operation> {
    prop_oneof![
        5 => (0..KEY_COUNT, payload()).prop_map(|(i, bytes)| Operation::Set(i, bytes)),
        2 => (0..KEY_COUNT).prop_map(Operation::Get),
        3 => (0..KEY_COUNT).prop_map(Operation::Delete),
        2 => (0..KEY_COUNT).prop_map(Operation::Contains),
        1 => Just(()).prop_map(|_| Operation::Clear),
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
