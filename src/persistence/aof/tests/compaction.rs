use super::*;
use crate::persistence::test_support::{crash_publication, publication_boundary};
use std::num::NonZeroU64;

fn apply(aof: &mut Aof, store: &mut Store, effects: Vec<Effect<'_>>) {
    let mut record = Batch::default();
    for effect in &effects {
        record.push(match *effect {
            Effect::Put(key, value, deadline) => Effect::Put(key, value, deadline),
            Effect::Delete(key) => Effect::Delete(key),
            Effect::Deadline(key, deadline) => Effect::Deadline(key, deadline),
        });
    }
    store.replay_effects(effects).unwrap();
    aof.append(record).unwrap();
}

#[test]
fn empty_compaction_rewrites_only_header_and_accepts_append() {
    let tmp = Scratch::new();
    let config = tmp.config(FsyncPolicy::Everysec);
    let (mut aof, mut store) = Aof::open(config.clone()).unwrap();
    for _ in 0..2 {
        apply(
            &mut aof,
            &mut store,
            vec![Effect::Put(b"removed", b"data", None)],
        );
        apply(&mut aof, &mut store, vec![Effect::Delete(b"removed")]);
        assert_eq!(aof.compact(&mut store).unwrap(), codec::HEADER.len() as u64);
        assert_eq!(aof.stats().current_file_records, 0);
        assert_eq!(aof.stats().unsynced_records, 0);
    }
    assert_eq!(aof.stats().compaction.count, 2);
    assert_eq!(aof.stats().records_written, 4);
    apply(&mut aof, &mut store, vec![Effect::Put(b"after", b"", None)]);
    assert_eq!(aof.stats().current_file_records, 1);
    assert_eq!(aof.stats().unsynced_records, 1);
    aof.periodic_sync().unwrap();
    assert_eq!(aof.stats().sync_count, 3);
    drop(aof);
    let (reopened, mut store) = Aof::open(config).unwrap();
    assert_eq!(reopened.stats().replayed_records, 1);
    assert_eq!(store.get(b"after"), Some(&Value::String(Vec::new())));
    assert_eq!(store.get(b"removed"), None);
}

#[test]
fn compaction_preserves_batch_results_and_removes_due_entries_before_clock_moves_backward() {
    let tmp = Scratch::new();
    let config = tmp.config(FsyncPolicy::No);
    let (mut aof, mut store) = Aof::open(config.clone()).unwrap();
    let wall = store.manual_clock(100, 1);
    let expiry = NonZeroU64::new;
    apply(
        &mut aof,
        &mut store,
        vec![
            Effect::Put(b"\0\xff", b"older", expiry(20)),
            Effect::Put(b"past", b"ttl", expiry(100)),
            Effect::Put(b"future", b"later", expiry(150)),
            Effect::Put(b"deleted", b"will be removed", None),
        ],
    );
    for _ in 0..20 {
        apply(
            &mut aof,
            &mut store,
            vec![
                Effect::Put(b"\0\xff", b"\r\n\0", expiry(20)),
                Effect::Put(b"empty", b"", None),
            ],
        );
    }
    apply(
        &mut aof,
        &mut store,
        vec![
            Effect::Deadline(b"\0\xff", None), // PERSIST
            Effect::Put(b"future", b"changed while retaining expiry", expiry(150)), // KEEPTTL
            Effect::Delete(b"deleted"),
        ],
    );
    let before = aof.stats();
    let size = aof.compact(&mut store).unwrap();
    assert!(size < before.size);
    assert_eq!(wall.load(Ordering::Relaxed), 101);
    assert_eq!(aof.stats().compaction_before_bytes, before.size);
    assert_eq!(aof.stats().current_file_records, 1);
    assert_eq!(aof.stats().records_written, before.records_written);
    wall.store(90, Ordering::Relaxed);
    assert_eq!(store.get(b"past"), None);
    assert_eq!(store.stats().expiration_index_entries, 1);
    let bytes = store.stats().dataset_bytes();
    drop(aof);
    let mut store = Store::new();
    store.manual_clock(90, 0);
    let (reopened, mut restored) = Aof::open_file(&config, store).unwrap();
    assert_eq!(reopened.stats().size, size);
    assert_eq!(restored.get(b"past"), None);
    assert_eq!(restored.get(b"deleted"), None);
    assert_eq!(
        restored.get(b"\0\xff"),
        Some(&Value::String(b"\r\n\0".to_vec()))
    );
    assert_eq!(restored.get(b"empty"), Some(&Value::String(Vec::new())));
    assert_eq!(restored.stats().dataset_bytes(), bytes);
    assert_eq!(restored.stats().expiration_index_entries, 1);
    let (_, _, deadline) = restored
        .live_entries(None)
        .find(|(key, _, _)| *key == b"future")
        .unwrap();
    assert_eq!(deadline, expiry(150));
}

#[test]
fn compaction_splits_large_images_and_holds_locks_across_rename() {
    let tmp = Scratch::new();
    let config = tmp.config(FsyncPolicy::No);
    let (mut aof, mut store) = Aof::open(config.clone()).unwrap();
    let data = vec![b'x'; 1024];
    for batch in 0..3u32 {
        let keys: Vec<_> = (0..1024)
            .map(|offset| (batch * 1024 + offset).to_le_bytes())
            .collect();
        apply(
            &mut aof,
            &mut store,
            keys.iter()
                .map(|key| Effect::Put(key, &data, None))
                .collect(),
        );
    }
    let before = aof.stats().size;
    let size = aof
        .compact_with(
            &mut store,
            sync_file,
            |from, to| {
                let blocked = || {
                    assert!(
                        Aof::open(config.clone())
                            .err()
                            .unwrap()
                            .to_string()
                            .contains("sidecar lock")
                    );
                    let file = OpenOptions::new().read(true).write(true).open(to).unwrap();
                    assert!(files::lock_file(&file).is_err());
                };
                blocked();
                fs::rename(from, to)?;
                blocked();
                Ok(())
            },
            files::sync_parent,
        )
        .unwrap();
    assert!(size.abs_diff(before) <= 16);
    let records = aof.stats().current_file_records;
    assert!(records > 1);
    drop(aof);
    let (aof, restored) = Aof::open(config).unwrap();
    assert_eq!(aof.stats().replayed_records, records);
    assert_eq!(restored.len(), 3072);
    assert_eq!(
        restored.stats().dataset_bytes(),
        store.stats().dataset_bytes()
    );
}

#[test]
fn compaction_pre_publish_failure_preserves_history_and_post_publish_failure_closes_writer() {
    let tmp = Scratch::new();
    let config = tmp.config(FsyncPolicy::No);
    let (mut aof, mut store) = Aof::open(config.clone()).unwrap();
    for value in [b"old", b"new"] {
        apply(&mut aof, &mut store, vec![Effect::Put(b"key", value, None)]);
    }
    let size = aof.stats().size;
    assert!(
        aof.compact_with(
            &mut store,
            |_| Err(io::Error::other("sync failed")),
            |_, _| panic!("published without sync"),
            files::sync_parent
        )
        .is_err()
    );
    assert_eq!(aof.stats().sync_errors, 1);
    assert_eq!(aof.stats().unsynced_records, 2);
    assert_eq!(aof.stats().size, size);
    assert!(
        aof.compact_with(
            &mut store,
            sync_file,
            |_, _| Err(io::Error::other("rename failed")),
            files::sync_parent
        )
        .is_err()
    );
    assert_eq!(aof.stats().current_file_records, 2);
    assert_eq!(aof.stats().compaction.count, 0);
    assert!(!aof.stats().failed);
    assert_eq!(fs::metadata(&config.path).unwrap().len(), size);
    assert_eq!(fs::read_dir(&tmp.0).unwrap().count(), 2);
    apply(
        &mut aof,
        &mut store,
        vec![Effect::Put(b"added", b"kept", None)],
    );
    assert!(
        aof.compact_with(
            &mut store,
            sync_file,
            |from, to| fs::rename(from, to),
            |_| Err(io::Error::other("directory sync failed"))
        )
        .is_err()
    );
    assert!(aof.stats().failed);
    assert!(aof.append(batch()).is_err());
    assert!(aof.finish().is_err());
    drop(aof);
    let (aof, mut recovered) = Aof::open(config).unwrap();
    assert_eq!(aof.stats().replayed_records, 1);
    assert_eq!(recovered.get(b"key"), Some(&Value::String(b"new".to_vec())));
    assert_eq!(
        recovered.get(b"added"),
        Some(&Value::String(b"kept".to_vec()))
    );
}

#[test]
fn process_crash_during_compaction_publication_keeps_committed_state() {
    if let Some(path) = std::env::var_os("FERRUMDB_TEST_PUBLICATION_PATH") {
        let config = AofConfig {
            path: path.into(),
            policy: FsyncPolicy::Always,
            recovery: RecoveryPolicy::Strict,
        };
        let (mut aof, mut store) = Aof::open(config).unwrap();
        aof.compact_with(
            &mut store,
            sync_file,
            publication_boundary,
            files::sync_parent,
        )
        .unwrap();
        panic!("child must be killed at the barrier");
    }
    for after_rename in [false, true] {
        let tmp = Scratch::new();
        let config = tmp.config(FsyncPolicy::Always);
        let (mut aof, mut store) = Aof::open(config.clone()).unwrap();
        apply(&mut aof, &mut store, vec![Effect::Put(b"a", b"old", None)]);
        apply(
            &mut aof,
            &mut store,
            vec![
                Effect::Put(b"a", b"batch-a", None),
                Effect::Put(b"b", b"batch-b", None),
            ],
        );
        drop(aof);
        crash_publication(
            "persistence::aof::tests::compaction::process_crash_during_compaction_publication_keeps_committed_state",
            &config.path,
            after_rename,
        );
        let (mut reopened, mut recovered) = Aof::open(config.clone()).unwrap();
        assert_eq!(
            reopened.stats().replayed_records,
            if after_rename { 1 } else { 2 }
        );
        assert_eq!(
            recovered.get(b"a"),
            Some(&Value::String(b"batch-a".to_vec()))
        );
        assert_eq!(
            recovered.get(b"b"),
            Some(&Value::String(b"batch-b".to_vec()))
        );
        apply(
            &mut reopened,
            &mut recovered,
            vec![Effect::Put(b"later", b"ok", None)],
        );
        drop(reopened);
        let (_, mut again) = Aof::open(config).unwrap();
        assert_eq!(again.get(b"later"), Some(&Value::String(b"ok".to_vec())));
    }
}

#[test]
fn snapshot_seed_syncs_filtered_state_and_refuses_to_replace_existing_history() {
    let tmp = Scratch::new();
    let config = tmp.config(FsyncPolicy::No);
    let mut store = Store::new();
    let now = store.manual_clock(100, 0);
    store
        .replay_effects(vec![
            Effect::Put(b"due", b"expired", NonZeroU64::new(100)),
            Effect::Put(b"live", b"saved", NonZeroU64::new(150)),
        ])
        .unwrap();
    let seeded = Aof::seed(&config, &mut store).unwrap();
    assert_eq!(seeded.stats().sync_count, 1);
    assert_eq!(seeded.stats().current_file_records, 1);
    assert_eq!(seeded.stats().unsynced_records, 0);
    now.store(80, Ordering::Relaxed);
    assert_eq!(store.get(b"due"), None);
    drop(seeded);
    let original = fs::read(&config.path).unwrap();
    assert_eq!(
        Aof::seed(&config, &mut Store::new()).err().unwrap().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&config.path).unwrap(), original);
    let mut store = Store::new();
    store.manual_clock(80, 0);
    let (_, mut reopened) = Aof::open_file(&config, store).unwrap();
    assert_eq!(reopened.get(b"due"), None);
    assert_eq!(
        reopened.get(b"live"),
        Some(&Value::String(b"saved".to_vec()))
    );
    assert_eq!(reopened.stats().expiration_index_entries, 1);
}
