use super::*;
use crate::persistence::codec::Effect;
use crate::storage::Value;
use std::cell::Cell;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

mod compaction;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        fs::create_dir_all("target").unwrap();
        loop {
            let path = PathBuf::from(format!(
                "target/aof-unit-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("{error}"),
            }
        }
    }

    fn config(&self, policy: FsyncPolicy) -> AofConfig {
        AofConfig {
            path: self.0.join("test.aof"),
            policy,
            recovery: RecoveryPolicy::Strict,
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn batch() -> Batch {
    let mut batch = Batch::default();
    batch.push(Effect::Put(b"\0\xff", b"hello\0", None));
    batch
}

#[test]
fn create_lock_append_and_recover_without_growing_file() {
    let tmp = Scratch::new();
    let config = tmp.config(FsyncPolicy::Always);
    let (mut aof, store) = Aof::open(config.clone()).unwrap();
    assert!(store.is_empty());
    assert_eq!(aof.stats().size, codec::HEADER.len() as u64);
    assert!(
        Aof::open(config.clone())
            .err()
            .unwrap()
            .to_string()
            .contains("lock")
    );
    let bytes = batch().finish().unwrap().len() as u64;
    aof.append(batch()).unwrap();
    aof.append(Batch::default()).unwrap();
    assert_eq!(aof.stats().records_written, 1);
    assert_eq!(aof.stats().size, codec::HEADER.len() as u64 + bytes);
    aof.finish().unwrap();
    drop(aof);

    let (mut aof, mut recovered) = Aof::open(config.clone()).unwrap();
    assert_eq!(
        recovered.get(b"\0\xff"),
        Some(&Value::String(b"hello\0".to_vec()))
    );
    assert_eq!(recovered.stats().dataset_bytes(), 8);
    assert_eq!(recovered.stats().successful_writes, 0);
    assert_eq!(aof.stats().records_written, 0);
    assert_eq!(aof.stats().replayed_records, 1);
    assert_eq!(fs::metadata(&config.path).unwrap().len(), aof.stats().size);
    aof.append(batch()).unwrap();
    drop(aof);
    let (aof, _) = Aof::open(config.clone()).unwrap();
    assert_eq!(aof.stats().replayed_records, 2);
    assert_eq!(aof.stats().size, codec::HEADER.len() as u64 + 2 * bytes);
}

#[derive(Default)]
struct FaultyFile {
    written: Vec<u8>,
    interrupt: bool,
    stop_after: Option<usize>,
    sync_fail: bool,
    flush_fail: bool,
    zero: bool,
    sync_count: Cell<usize>,
}

impl Write for FaultyFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if std::mem::take(&mut self.interrupt) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if self.zero {
            return Ok(0);
        }
        let allowed = self
            .stop_after
            .unwrap_or(usize::MAX)
            .saturating_sub(self.written.len());
        if allowed == 0 {
            return Err(io::Error::other("injected write failure"));
        }
        let n = bytes.len().min(allowed).min(3);
        self.written.extend_from_slice(&bytes[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.flush_fail {
            return Err(io::Error::other("injected flush failure"));
        }
        Ok(())
    }
}

impl JournalFile for FaultyFile {
    fn sync(&self) -> io::Result<()> {
        self.sync_count.set(self.sync_count.get() + 1);
        if self.sync_fail {
            Err(io::Error::other("injected sync failure"))
        } else {
            Ok(())
        }
    }
}

fn simulated(file: FaultyFile, policy: FsyncPolicy) -> Aof<FaultyFile> {
    Aof::new(file, policy)
}

#[test]
fn short_interrupted_writes_and_both_sync_policies() {
    for policy in [FsyncPolicy::Always, FsyncPolicy::No] {
        let mut aof = simulated(
            FaultyFile {
                interrupt: true,
                ..FaultyFile::default()
            },
            policy,
        );
        aof.append(batch()).unwrap();
        let count = usize::from(policy == FsyncPolicy::Always);
        assert_eq!(aof.file.sync_count.get(), count);
        assert_eq!(aof.file.written, batch().finish().unwrap());
        assert_eq!(aof.stats().size, aof.file.written.len() as u64);
        aof.finish().unwrap();
        assert_eq!(aof.file.sync_count.get(), count + 1);
    }
}

#[test]
fn partial_append_is_terminal_and_counts_only_accepted_bytes() {
    let mut aof = simulated(
        FaultyFile {
            stop_after: Some(5),
            ..FaultyFile::default()
        },
        FsyncPolicy::Always,
    );
    assert!(aof.append(batch()).is_err());
    assert!(aof.stats().failed);
    assert_eq!(aof.stats().size, 5);
    assert_eq!(aof.stats().write_errors, 1);
    assert_eq!(aof.stats().records_written, 0);
    assert!(aof.append(batch()).is_err());
    assert!(aof.finish().is_err());
    assert_eq!(aof.file.sync_count.get(), 0);
    assert_eq!(aof.file.written.len(), 5);
}

#[test]
fn failed_sync_is_terminal_even_if_the_full_record_was_written() {
    for policy in [FsyncPolicy::Always, FsyncPolicy::No] {
        let mut aof = simulated(
            FaultyFile {
                sync_fail: true,
                ..FaultyFile::default()
            },
            policy,
        );
        assert_eq!(aof.append(batch()).is_err(), policy == FsyncPolicy::Always);
        assert!(aof.finish().is_err());
        assert_eq!(aof.stats().records_written, 1);
        assert_eq!(aof.stats().sync_errors, 1);
        assert_eq!(aof.stats().write_errors, 0);
        assert!(aof.append(batch()).is_err());
        assert_eq!(aof.file.sync_count.get(), 1);
    }
}

#[test]
fn a_zero_length_write_is_terminal_before_a_record_exists() {
    let mut aof = simulated(
        FaultyFile {
            zero: true,
            ..FaultyFile::default()
        },
        FsyncPolicy::Always,
    );
    assert_eq!(
        aof.append(batch()).unwrap_err().kind(),
        io::ErrorKind::WriteZero
    );
    assert_eq!(aof.stats().size, 0);
    assert_eq!(aof.stats().records_written, 0);
    assert_eq!(aof.stats().unsynced_records, 0);
    assert_eq!(aof.stats().write_errors, 1);
    assert!(aof.finish().is_err());
}

#[test]
fn everysec_syncs_only_dirty_records_and_final_sync_is_independent() {
    let mut aof = simulated(FaultyFile::default(), FsyncPolicy::Everysec);
    aof.periodic_sync().unwrap();
    assert_eq!(aof.file.sync_count.get(), 0);
    aof.append(batch()).unwrap();
    aof.append(batch()).unwrap();
    assert_eq!(aof.stats().unsynced_records, 2);
    assert_eq!(aof.stats().sync_count, 0);
    aof.periodic_sync().unwrap();
    assert_eq!(aof.stats().unsynced_records, 0);
    assert_eq!(aof.stats().sync_count, 1);
    aof.periodic_sync().unwrap();
    assert_eq!(aof.file.sync_count.get(), 1);
    aof.append(batch()).unwrap();
    aof.finish().unwrap();
    assert_eq!(aof.file.sync_count.get(), 2);
    assert_eq!(aof.stats().unsynced_records, 0);
    assert_eq!(aof.stats().records_written, 3);
}

#[test]
fn periodic_flush_or_sync_failure_never_retries_the_complete_record() {
    for flush_fail in [false, true] {
        let mut aof = simulated(
            FaultyFile {
                flush_fail,
                sync_fail: !flush_fail,
                ..FaultyFile::default()
            },
            FsyncPolicy::Everysec,
        );
        aof.append(batch()).unwrap();
        assert!(aof.periodic_sync().is_err());
        assert!(aof.append(batch()).is_err());
        assert!(aof.finish().is_err());
        assert!(aof.periodic_sync().is_err());
        let stats = aof.stats();
        assert_eq!(stats.sync_errors, 1);
        assert_eq!(stats.sync_count, 0);
        assert_eq!(stats.write_errors, 0);
        assert_eq!(stats.unsynced_records, 1);
        assert_eq!(stats.records_written, 1);
        assert_eq!(aof.file.sync_count.get(), usize::from(!flush_fail));
        assert_eq!(aof.file.written, batch().finish().unwrap());
    }
}

fn batch_pair() -> Vec<u8> {
    let mut batch = Batch::default();
    batch.push(Effect::Put(b"left", b"1", None));
    batch.push(Effect::Put(b"right", b"2", None));
    batch.finish().unwrap()
}

#[test]
fn tail_repair_backs_up_all_bytes_and_never_replays_an_incomplete_batch() {
    let prefix = [codec::HEADER.as_slice(), &batch().finish().unwrap()].concat();
    let tail = batch_pair();
    for split in [1, 3, 4, 12, tail.len() - 4, tail.len() - 1] {
        let tmp = Scratch::new();
        let mut config = tmp.config(FsyncPolicy::No);
        let original = [&prefix[..], &tail[..split]].concat();
        fs::write(&config.path, &original).unwrap();
        assert!(
            Aof::open(config.clone())
                .err()
                .unwrap()
                .to_string()
                .contains("truncated")
        );
        assert_eq!(fs::read(&config.path).unwrap(), original);

        let backup = tmp.0.join("test.aof.tail-backup");
        fs::write(&backup, b"previous backup").unwrap();
        config.recovery = RecoveryPolicy::TruncateTail;
        let (mut aof, mut store) = Aof::open(config.clone()).unwrap();
        assert_eq!(aof.stats().repaired_bytes, split as u64);
        assert_eq!(aof.stats().replayed_records, 1);
        assert_eq!(aof.stats().sync_count, 1);
        assert_eq!(aof.stats().size, prefix.len() as u64);
        assert_eq!(fs::read(&backup).unwrap(), b"previous backup");
        assert_eq!(
            fs::read(tmp.0.join("test.aof.tail-backup.1")).unwrap(),
            original
        );
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(b"left"), None);
        assert_eq!(store.get(b"right"), None);
        assert_eq!(aof.stats().records_written, 0);
        aof.append(batch()).unwrap();
        aof.finish().unwrap();
        drop(aof);

        let (again, store) = Aof::open(config).unwrap();
        assert_eq!(again.stats().replayed_records, 2);
        assert_eq!(again.stats().repaired_bytes, 0);
        assert_eq!(again.stats().sync_count, 0);
        assert_eq!(store.len(), 1);
        assert!(!tmp.0.join("test.aof.tail-backup.2").exists());
    }
}

#[test]
fn repair_rejects_bad_headers_lengths_checksums_and_corrupt_interior_records() {
    let tmp = Scratch::new();
    let mut config = tmp.config(FsyncPolicy::Always);
    config.recovery = RecoveryPolicy::TruncateTail;
    let mut corrupt = batch_pair();
    let last = corrupt.len() - 1;
    corrupt[last] ^= 1;
    let mut bad_partial_checksum = batch_pair();
    let checksum = bad_partial_checksum.len() - 4;
    bad_partial_checksum[checksum] ^= 1;
    bad_partial_checksum.truncate(checksum + 1);
    let mut version = *codec::HEADER;
    version[10] = 2;
    for data in [
        Vec::new(),
        b"FERRU".to_vec(),
        [b"x".as_slice(), &codec::HEADER[1..]].concat(),
        version.to_vec(),
        [codec::HEADER.as_slice(), &[0; 4]].concat(),
        [codec::HEADER.as_slice(), &[255; 5]].concat(),
        [codec::HEADER.as_slice(), corrupt.as_slice()].concat(),
        [codec::HEADER.as_slice(), corrupt.as_slice(), &batch_pair()].concat(),
        [codec::HEADER.as_slice(), &bad_partial_checksum].concat(),
    ] {
        fs::write(&config.path, &data).unwrap();
        assert!(Aof::open(config.clone()).is_err());
        assert_eq!(fs::read(&config.path).unwrap(), data);
        assert!(!tmp.0.join("test.aof.tail-backup").exists());
    }
}

#[test]
fn backup_and_truncate_failures_leave_the_original_bytes_available() {
    let tmp = Scratch::new();
    let config = tmp.config(FsyncPolicy::No);
    let data = [codec::HEADER.as_slice(), &[1, 2]].concat();
    fs::write(&config.path, &data).unwrap();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&config.path)
        .unwrap();
    let end = codec::HEADER.len() as u64;
    let error = repair_tail(
        &mut file,
        end,
        |_| Err(io::Error::other("injected backup failure")),
        |_, _| panic!("must not truncate without a backup"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("back up"));
    assert_eq!(fs::read(&config.path).unwrap(), data);
    let error = repair_tail(
        &mut file,
        end,
        |file| backup_journal(file, &config.path, data.len() as u64),
        |_, _| Err(io::Error::other("injected truncation failure")),
    )
    .unwrap_err();
    assert!(error.to_string().contains("truncate"));
    assert_eq!(fs::read(&config.path).unwrap(), data);
    assert_eq!(fs::read(tmp.0.join("test.aof.tail-backup")).unwrap(), data);
}

#[test]
fn recovery_deletions_are_durable_and_prevent_backward_clock_resurrection() {
    for policy in [FsyncPolicy::Always, FsyncPolicy::Everysec, FsyncPolicy::No] {
        let tmp = Scratch::new();
        let config = tmp.config(policy);
        let (mut aof, _) = Aof::open(config.clone()).unwrap();
        let mut batch = Batch::default();
        for key in [b"due".as_slice(), b"persisted", b"replaced"] {
            batch.push(Effect::Put(key, b"v", std::num::NonZeroU64::new(100)));
        }
        batch.push(Effect::Deadline(b"persisted", None));
        batch.push(Effect::Put(b"replaced", b"new", None));
        aof.append(batch).unwrap();
        aof.finish().unwrap();
        drop(aof);

        let mut clock_error = Store::new();
        clock_error.manual_clock(u64::MAX, 1);
        let original = fs::read(&config.path).unwrap();
        assert!(
            Aof::open_file(&config, clock_error)
                .err()
                .unwrap()
                .to_string()
                .contains("clock")
        );
        assert_eq!(fs::read(&config.path).unwrap(), original);

        let mut store = Store::new();
        let now = store.manual_clock(100, 1);
        let (aof, mut recovered) = Aof::open_file(&config, store).unwrap();
        assert_eq!(now.load(Ordering::Relaxed), 101);
        assert_eq!(recovered.get(b"due"), None);
        assert_eq!(
            recovered.get(b"persisted"),
            Some(&Value::String(b"v".to_vec()))
        );
        assert_eq!(
            recovered.get(b"replaced"),
            Some(&Value::String(b"new".to_vec()))
        );
        assert_eq!(recovered.stats().expired_keys, 0);
        assert_eq!(aof.stats().replayed_records, 1);
        assert_eq!(aof.stats().recovery_expirations, 1);
        assert_eq!(aof.stats().recovery_records, 1);
        assert_eq!(aof.stats().records_written, 1);
        assert_eq!(aof.stats().unsynced_records, 0);
        assert_eq!(aof.stats().sync_count, 1);
        let size = aof.stats().size;
        drop(aof);

        let mut store = Store::new();
        store.manual_clock(99, 0);
        let (again, mut recovered) = Aof::open_file(&config, store).unwrap();
        assert_eq!(recovered.get(b"due"), None);
        assert_eq!(recovered.len(), 2);
        assert_eq!(again.stats().replayed_records, 2);
        assert_eq!(again.stats().recovery_expirations, 0);
        assert_eq!(again.stats().records_written, 0);
        assert_eq!(again.stats().size, size);
    }
}

#[test]
fn failed_recovery_sync_cannot_report_durable_expiration() {
    let mut aof = simulated(
        FaultyFile {
            sync_fail: true,
            ..FaultyFile::default()
        },
        FsyncPolicy::No,
    );
    let mut store = Store::new();
    store
        .replay_effects(vec![Effect::Put(
            b"due",
            b"v",
            std::num::NonZeroU64::new(100),
        )])
        .unwrap();
    assert!(aof.persist_recovery_expirations(&mut store, 100).is_err());
    assert_eq!(aof.stats().sync_errors, 1);
    assert_eq!(aof.stats().sync_count, 0);
    assert_eq!(aof.stats().unsynced_records, 1);
    assert!(aof.stats().failed);
}
