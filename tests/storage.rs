use ferrumdb::storage::{Store, Value};

fn string(bytes: &[u8]) -> Value {
    Value::String(bytes.to_vec())
}

#[test]
fn new_and_default_start_empty() {
    for mut store in [Store::new(), Store::default()] {
        assert!(store.is_empty());
        assert_eq!(store.len(), 0);
        assert_eq!(store.get(b"missing"), None);
        assert!(!store.contains_key(b"missing"));
        assert_eq!(store.delete(b"missing"), None);
        store.clear();
        assert!(store.is_empty());
    }
}

#[test]
fn borrowed_lookup_survives_the_lookup_buffer() {
    let mut store = Store::new();
    {
        let key = b"key".to_vec();
        let value = string(b"payload");
        assert_eq!(store.set(key, value), None);
    }
    let result = {
        let buffer = b"[key]".to_vec();
        store.get(&buffer[1..4])
    };
    assert_eq!(result, Some(&string(b"payload")));
    assert_eq!(store.get(b"key"), Some(&string(b"payload")));
    assert!(store.contains_key(b"key"));
    assert_eq!(store.len(), 1);
}

#[test]
fn consecutive_overwrites_return_the_previous_value() {
    let mut store = Store::new();
    assert_eq!(store.set(b"k".to_vec(), string(b"first")), None);
    for (old, new) in [("first", "second"), ("second", "third"), ("third", "third")] {
        let previous = store.set(b"k".to_vec(), string(new.as_bytes()));
        assert_eq!(previous, Some(string(old.as_bytes())));
        assert_eq!(store.get(b"k"), Some(&string(new.as_bytes())));
        assert_eq!(store.len(), 1);
    }
}

#[test]
fn returned_values_outlive_reinsertion_and_the_store() {
    let (previous, removed) = {
        let mut store = Store::new();
        store.set(b"k".to_vec(), string(b"first"));
        let previous = store.set(b"k".to_vec(), string(b"second"));
        let removed = store.delete(b"k");
        assert_eq!(store.delete(b"k"), None);
        assert!(!store.contains_key(b"k"));
        assert!(store.is_empty());
        assert_eq!(store.set(b"k".to_vec(), string(b"third")), None);
        assert_eq!(store.get(b"k"), Some(&string(b"third")));
        (previous, removed)
    };
    assert_eq!(previous, Some(string(b"first")));
    assert_eq!(removed, Some(string(b"second")));
}

#[test]
fn empty_key_and_value_are_present_until_deleted() {
    let mut store = Store::new();
    assert_eq!(store.set(Vec::new(), string(b"")), None);
    assert!(store.contains_key(b""));
    assert_eq!(store.get(b""), Some(&string(b"")));
    assert_eq!(store.get(b"\0"), None);
    assert_eq!(store.delete(b""), Some(string(b"")));
    assert_eq!(store.get(b""), None);
}

#[test]
fn keys_preserve_case_prefixes_and_binary_delimiters() {
    let keys: &[&[u8]] = &[
        b"key",
        b"KEY",
        b"key\0",
        b"key\0\xff",
        b"key\0\xfe",
        b"key\r\n",
        "水🦀".as_bytes(),
        b"\xff\r\n\0",
    ];
    let mut store = Store::new();
    for &key in keys {
        assert_eq!(store.set(key.to_vec(), string(key)), None);
    }
    assert_eq!(store.len(), keys.len());
    for &key in keys {
        assert_eq!(store.get(key), Some(&string(key)));
    }
    assert_eq!(store.get(b"Key"), None);
}

#[test]
fn updating_and_deleting_one_key_preserves_its_neighbor() {
    let mut store = Store::new();
    store.set(b"a".to_vec(), string(b"1"));
    store.set(b"ab".to_vec(), string(b"2"));
    assert_eq!(store.set(b"a".to_vec(), string(b"3")), Some(string(b"1")));
    assert_eq!(store.get(b"ab"), Some(&string(b"2")));
    assert_eq!(store.delete(b"a"), Some(string(b"3")));
    assert_eq!(store.delete(b"missing"), None);
    assert_eq!(store.get(b"ab"), Some(&string(b"2")));
    assert_eq!(store.len(), 1);
}

#[test]
fn growth_clear_and_reuse_preserve_exact_values() {
    const COUNT: u32 = 10_000;
    let mut store = Store::new();
    for i in 0..COUNT {
        assert_eq!(
            store.set(i.to_be_bytes().to_vec(), string(&i.to_le_bytes())),
            None
        );
    }
    assert_eq!(store.len(), COUNT as usize);
    for i in 0..COUNT {
        assert_eq!(store.get(&i.to_be_bytes()), Some(&string(&i.to_le_bytes())));
    }
    store.clear();
    assert_eq!(store.len(), 0);
    assert!(store.is_empty());
    for i in 0..COUNT {
        assert!(!store.contains_key(&i.to_be_bytes()));
    }
    assert_eq!(
        store.set(42u32.to_be_bytes().to_vec(), string(b"new")),
        None
    );
    assert_eq!(store.get(&42u32.to_be_bytes()), Some(&string(b"new")));
}

#[test]
fn large_payloads_survive_lookup_overwrite_and_removal() {
    let mut store = Store::new();
    let first: Vec<u8> = (0..=255).cycle().take(1024 * 1024).collect();
    let second: Vec<u8> = (0..=255).rev().cycle().take(1024 * 1024).collect();
    store.set(b"large".to_vec(), string(&first));
    let Some(Value::String(bytes)) = store.get(b"large") else {
        panic!("missing large value");
    };
    assert_eq!(bytes, &first);
    let old = store.set(b"large".to_vec(), string(&second));
    assert_eq!(old, Some(Value::String(first)));
    assert_eq!(store.delete(b"large"), Some(Value::String(second)));
    assert!(store.is_empty());
}
