use super::*;
use crate::persistence::codec::Effect;
use crate::storage::Value;
use std::cell::Cell;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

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
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("test.aof"));
        let _ = fs::remove_dir(&self.0);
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
    sync_count: Cell<usize>,
}

impl Write for FaultyFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if std::mem::take(&mut self.interrupt) {
            return Err(io::ErrorKind::Interrupted.into());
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
    Aof {
        file,
        stats: PersistenceStats {
            policy: Some(policy),
            ..PersistenceStats::default()
        },
        failure: None,
    }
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
