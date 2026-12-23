use super::*;
use crate::persistence::codec::{Batch, Effect};
use crate::persistence::test_support::{Scratch, crash_publication, publication_boundary};
use crate::storage::Value;
use std::fs;
use std::num::NonZeroU64;
use std::sync::atomic::Ordering::Relaxed;

fn contents(store: &Store) -> Vec<u8> {
    let mut bytes = Vec::new();
    encode(&mut bytes, store, Some(100)).unwrap();
    bytes
}

fn put(store: &mut Store, key: &[u8], value: &[u8], deadline: u64) {
    store
        .replay_effects(vec![Effect::Put(key, value, NonZeroU64::new(deadline))])
        .unwrap();
}

fn decode_bytes(bytes: &[u8], store: &mut Store) -> io::Result<()> {
    decode(&mut &bytes[..], bytes.len() as u64, store)
}

#[test]
fn empty_and_single_entry_snapshots_are_complete() {
    let mut store = Store::new();
    let empty = contents(&store);
    assert_eq!(empty.len(), HEADER.len() + FOOTER_SIZE);
    let mut restored = Store::new();
    decode_bytes(&empty, &mut restored).unwrap();
    assert!(restored.is_empty());
    put(&mut store, b"", b"", 0);
    decode_bytes(&contents(&store), &mut restored).unwrap();
    assert_eq!(restored.get(b""), Some(&Value::String(Vec::new())));
    assert_eq!(restored.stats().key_count, 1);
}

#[test]
fn snapshot_streams_binary_large_and_volatile_records_without_mutating_source() {
    let mut store = Store::new();
    let now = store.manual_clock(100, 1);
    let big = vec![0xff; crate::protocol::MAX_BULK_SIZE];
    put(&mut store, b"\0\r\n\xff", &big, 0);
    put(&mut store, b"empty", b"", 0);
    put(&mut store, b"volatile", b"\0\x80", 150);
    put(&mut store, b"due", b"x", 100);
    let before = store.stats();
    let tmp = Scratch::new();
    let path = tmp.0.join("binary.snap");
    let size = save(&path, &store).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().len(), size);
    assert_eq!(now.load(Relaxed), 101);
    assert_eq!(store.stats(), before);
    let mut restored = Store::new();
    let wall = restored.manual_clock(120, 0);
    decode_bytes(&fs::read(&path).unwrap(), &mut restored).unwrap();
    assert_eq!(restored.len(), 3);
    assert_eq!(restored.get(b"\0\r\n\xff"), Some(&Value::String(big)));
    assert_eq!(restored.get(b"empty"), Some(&Value::String(Vec::new())));
    let (_, _, deadline) = restored
        .live_entries(None)
        .find(|(key, _, _)| *key == b"volatile")
        .unwrap();
    assert_eq!(deadline.map(NonZeroU64::get), Some(150));
    assert_eq!(restored.stats().expiration_index_entries, 1);
    assert_eq!(
        restored.stats().dataset_bytes(),
        crate::protocol::MAX_BULK_SIZE + 4 + 5 + 8 + 2
    );
    wall.store(150, Relaxed);
    restored.discard_image_expirations(Some(150));
    wall.store(125, Relaxed);
    assert_eq!(restored.get(b"volatile"), None);
    assert_eq!(restored.get(b"due"), None);
    assert_eq!(restored.stats().expiration_index_entries, 0);
}

#[test]
fn rejects_version_bad_lengths_checksums_truncation_missing_records_and_trailing_data() {
    let mut store = Store::new();
    put(&mut store, b"key", b"data", 200);
    let original = contents(&store);
    let mut version = original.clone();
    version[10] = 2;
    let mut oversized = original.clone();
    oversized[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
    let mut checksum = original.clone();
    checksum[20] ^= 1;
    let mut footer = original.clone();
    *footer.last_mut().unwrap() ^= 1;
    let missing = [HEADER.as_slice(), &original[original.len() - FOOTER_SIZE..]].concat();
    let trailing = [&original[..], b"trailing"].concat();
    for (bad, reason) in [
        (&version[..], "version"),
        (&oversized[..], "length"),
        (&checksum[..], "checksum"),
        (&footer[..], "checksum"),
        (&missing[..], "key count"),
        (&trailing[..], "footer length"),
        (&original[..original.len() - FOOTER_SIZE], "footer"),
        (&original[..original.len() - 1], "footer"),
        (&original[..19], "truncated"),
    ] {
        let error = decode_bytes(bad, &mut Store::new()).unwrap_err();
        assert!(error.to_string().contains(reason), "{reason}: {error}");
    }
}

#[test]
fn rejects_duplicate_snapshot_keys_and_non_put_effects() {
    let mut store = Store::new();
    put(&mut store, b"a", b"b", 0);
    let once = contents(&store);
    let footer = once.len() - FOOTER_SIZE;
    let frame = &once[HEADER.len()..footer];
    let duplicate = [HEADER.as_slice(), frame, frame, &once[footer..]].concat();
    assert!(
        decode_bytes(&duplicate, &mut Store::new())
            .unwrap_err()
            .to_string()
            .contains("duplicate")
    );

    let mut batch = Batch::default();
    batch.push(Effect::Delete(b"a"));
    let delete = [HEADER.as_slice(), &batch.finish().unwrap(), &once[footer..]].concat();
    assert!(
        decode_bytes(&delete, &mut Store::new())
            .unwrap_err()
            .to_string()
            .contains("expects Put")
    );
}

#[test]
fn serialization_sync_and_publish_failures_leave_previous_snapshot_intact() {
    struct NoSpace {
        remaining: usize,
    }
    impl Write for NoSpace {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let n = bytes.len().min(self.remaining);
            if n == 0 {
                return Err(io::Error::other("disk full"));
            }
            self.remaining -= n;
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let tmp = Scratch::new();
    let path = tmp.0.join("safe.snap");
    let mut store = Store::new();
    put(&mut store, b"previous", b"data", 0);
    save(&path, &store).unwrap();
    let original = fs::read(&path).unwrap();
    put(&mut store, b"new", b"data", 0);
    assert!(encode(&mut NoSpace { remaining: 16 }, &store, None).is_err());
    assert!(
        save_with(
            &path,
            &store,
            |_| Err(io::Error::other("sync failed")),
            |_, _| panic!("published before sync")
        )
        .is_err()
    );
    assert!(
        save_with(
            &path,
            &store,
            |f| f.sync_all(),
            |_, _| Err(io::Error::other("rename failed"))
        )
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 2);
    assert_eq!(load(&path).unwrap().len(), 1);
    let other = tmp.0.join("untouchable");
    fs::write(&other, b"user file").unwrap();
    assert!(save(&other, &store).is_err());
    assert_eq!(fs::read(&other).unwrap(), b"user file");
}

#[test]
fn process_crash_during_snapshot_publication_keeps_one_complete_image() {
    if let Some(path) = std::env::var_os("FERRUMDB_TEST_PUBLICATION_PATH") {
        let mut store = Store::new();
        put(&mut store, b"new-a", b"value", 0);
        put(&mut store, b"new-b", b"value", 0);
        save_with(
            Path::new(&path),
            &store,
            |f| f.sync_all(),
            publication_boundary,
        )
        .unwrap();
        panic!("child must be killed at the barrier");
    }
    for after_rename in [false, true] {
        let tmp = Scratch::new();
        let path = tmp.0.join("restore.snap");
        let mut store = Store::new();
        put(&mut store, b"old", b"record", 0);
        save(&path, &store).unwrap();
        crash_publication(
            "persistence::snapshot::tests::process_crash_during_snapshot_publication_keeps_one_complete_image",
            &path,
            after_rename,
        );
        for _ in 0..2 {
            let mut restored = load(&path).unwrap();
            assert_eq!(restored.contains_key(b"old"), !after_rename);
            assert_eq!(restored.contains_key(b"new-a"), after_rename);
            assert_eq!(restored.contains_key(b"new-b"), after_rename);
        }
    }
}
