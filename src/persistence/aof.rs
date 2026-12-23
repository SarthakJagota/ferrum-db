use super::codec::{self, Batch};
use crate::storage::Store;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// File synchronization policy for the append-only journal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FsyncPolicy {
    /// Request a file sync before acknowledging each mutation batch.
    #[default]
    Always,
    /// Acknowledge writes before syncing them on the maintenance schedule.
    Everysec,
    /// Leave per-record writeback to the OS. Sync at graceful shutdown.
    No,
}

impl FsyncPolicy {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Everysec => "everysec",
            Self::No => "no",
        }
    }
}

/// Startup policy when a journal ends with an incomplete frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecoveryPolicy {
    /// Refuse startup on any damaged record.
    #[default]
    Strict,
    /// Back up the original and truncate only a structurally incomplete tail.
    TruncateTail,
}

/// Opt-in journal configuration for a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AofConfig {
    pub path: PathBuf,
    pub policy: FsyncPolicy,
    pub recovery: RecoveryPolicy,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PersistenceStats {
    pub policy: Option<FsyncPolicy>,
    pub size: u64,
    pub records_written: u64,
    pub write_errors: u64,
    pub sync_count: u64,
    pub sync_errors: u64,
    pub sync_micros: u64,
    pub unsynced_records: u64,
    pub replayed_records: u64,
    pub repaired_bytes: u64,
    pub recovery_expirations: u64,
    pub recovery_records: u64,
    pub failed: bool,
}

pub(crate) trait JournalFile: Write {
    fn sync(&self) -> io::Result<()>;
}

impl JournalFile for File {
    fn sync(&self) -> io::Result<()> {
        self.sync_all()
    }
}

pub(crate) struct Aof<F = File> {
    file: F,
    stats: PersistenceStats,
    failure: Option<String>,
    #[cfg(test)]
    fail_sync: bool,
}

impl Aof<File> {
    #[cfg(test)]
    pub(crate) fn read_only_for_test(file: File) -> Self {
        Self::new(file, FsyncPolicy::Always)
    }

    #[cfg(test)]
    pub(crate) fn fail_sync_for_test(&mut self) {
        self.fail_sync = true;
    }

    pub(crate) fn open(config: AofConfig) -> io::Result<(Self, Store)> {
        Self::open_file(&config, Store::new()).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("AOF {}: {error}", config.path.display()),
            )
        })
    }

    fn open_file(config: &AofConfig, mut store: Store) -> io::Result<(Self, Store)> {
        // Read/write access permits truncation under the same lock used for replay.
        let mut options = OpenOptions::new();
        options.read(true).write(true);
        let (mut file, created) = match options.clone().create_new(true).open(&config.path) {
            Ok(file) => (file, true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                (options.open(&config.path)?, false)
            }
            Err(error) => return Err(error),
        };
        file.try_lock().map_err(|error| {
            let error = io::Error::from(error);
            io::Error::new(
                error.kind(),
                format!("cannot obtain exclusive journal lock: {error}"),
            )
        })?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(codec::invalid("AOF must be a regular file"));
        }
        let original_size = metadata.len();
        if created {
            file.write_all(codec::HEADER)?;
            let mut aof = Self::new(file, config.policy);
            aof.stats.size = codec::HEADER.len() as u64;
            if config.policy == FsyncPolicy::Always {
                aof.sync()?;
            }
            return Ok((aof, store));
        }

        let (offset, replayed_records) =
            replay_prefix(&mut file, &mut store, original_size, config.recovery)?;
        // A failed clock read must leave the journal untouched, including its tail.
        let recovery_time = store.recovery_time().map_err(|error| {
            io::Error::other(format!("clock unavailable during AOF recovery: {error:?}"))
        })?;

        let repaired_bytes = original_size - offset;
        if repaired_bytes != 0 {
            repair_tail(
                &mut file,
                offset,
                |file| backup_journal(file, &config.path, original_size),
                File::set_len,
            )?;
        }
        file.seek(SeekFrom::Start(offset))?;
        let mut aof = Self::new(file, config.policy);
        aof.stats.size = offset;
        aof.stats.replayed_records = replayed_records;
        aof.stats.repaired_bytes = repaired_bytes;
        if repaired_bytes != 0 {
            aof.sync()?;
        }
        if let Some(now) = recovery_time {
            aof.persist_recovery_expirations(&mut store, now)?;
        }
        store.reset_recovery_events();
        Ok((aof, store))
    }
}

fn replay_prefix(
    file: &mut File,
    store: &mut Store,
    size: u64,
    recovery: RecoveryPolicy,
) -> io::Result<(u64, u64)> {
    let mut reader = BufReader::new(file);
    codec::read_header(&mut reader)
        .map_err(|error| io::Error::new(error.kind(), format!("invalid AOF header: {error}")))?;
    let mut offset = codec::HEADER.len() as u64;
    let mut records = 0;
    while offset < size {
        let wire = match codec::read_frame(&mut reader, size - offset) {
            Err(error)
                if recovery == RecoveryPolicy::TruncateTail
                    && error.kind() == io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            result => result.map_err(|error| record_error(offset, error))?,
        };
        codec::decode(&wire[4..wire.len() - 4])
            .and_then(|effects| store.replay_effects(effects))
            .map_err(|error| record_error(offset, error))?;
        offset += wire.len() as u64;
        records += 1;
    }
    Ok((offset, records))
}

fn record_error(offset: u64, error: io::Error) -> io::Error {
    io::Error::new(
        error.kind(),
        format!("invalid AOF record at byte {offset}: {error}"),
    )
}

fn repair_tail(
    file: &mut File,
    offset: u64,
    backup: impl FnOnce(&mut File) -> io::Result<()>,
    truncate: impl FnOnce(&File, u64) -> io::Result<()>,
) -> io::Result<()> {
    backup(file)
        .map_err(|error| io::Error::new(error.kind(), format!("cannot back up AOF: {error}")))?;
    truncate(file, offset).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("cannot truncate AOF to byte {offset}: {error}"),
        )
    })
}

fn backup_journal(file: &mut File, source: &Path, size: u64) -> io::Result<()> {
    file.seek(SeekFrom::Start(0))?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    for index in 0..1000 {
        let mut name = source.as_os_str().to_os_string();
        name.push(".tail-backup");
        if index > 0 {
            name.push(format!(".{index}"));
        }
        let mut backup = match options.open(&name) {
            Ok(backup) => backup,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        };
        let result = (|| {
            if io::copy(&mut file.take(size), &mut backup)? != size {
                return Err(codec::invalid("AOF changed length while backing up"));
            }
            backup.sync_all()
        })();
        drop(backup);
        if result.is_err() {
            let _ = std::fs::remove_file(&name);
        }
        return result;
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "no unused AOF backup name",
    ))
}

impl<F: JournalFile> Aof<F> {
    fn new(file: F, policy: FsyncPolicy) -> Self {
        Self {
            file,
            stats: PersistenceStats {
                policy: Some(policy),
                ..PersistenceStats::default()
            },
            failure: None,
            #[cfg(test)]
            fail_sync: false,
        }
    }

    pub(crate) fn stats(&self) -> PersistenceStats {
        self.stats
    }

    fn persist_recovery_expirations(&mut self, store: &mut Store, now: u64) -> io::Result<()> {
        loop {
            let (removed, batch) = store.recovery_expiration_batch(now);
            if removed == 0 {
                break;
            }
            self.append(batch)?;
            self.stats.recovery_expirations += removed as u64;
            self.stats.recovery_records += 1;
        }
        // Startup is the durability boundary for recovery-generated deletes.
        if self.stats.unsynced_records != 0 {
            self.sync()?;
        }
        Ok(())
    }

    pub(crate) fn append(&mut self, batch: Batch) -> io::Result<()> {
        self.check_health()?;
        let result = batch.finish().and_then(|frame| {
            if frame.is_empty() {
                return Ok(false);
            }
            CountWrites {
                inner: &mut self.file,
                size: &mut self.stats.size,
            }
            .write_all(&frame)?;
            self.stats.records_written = self.stats.records_written.saturating_add(1);
            self.stats.unsynced_records = self.stats.unsynced_records.saturating_add(1);
            Ok(true)
        });
        match result {
            Ok(true) if self.stats.policy == Some(FsyncPolicy::Always) => self.sync(),
            Ok(_) => Ok(()),
            Err(error) => {
                self.stats.write_errors = self.stats.write_errors.saturating_add(1);
                Err(self.fail("append", error))
            }
        }
    }

    pub(crate) fn periodic_sync(&mut self) -> io::Result<()> {
        self.check_health()?;
        if self.stats.policy == Some(FsyncPolicy::Everysec) && self.stats.unsynced_records != 0 {
            self.sync()?;
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> io::Result<()> {
        self.check_health()?;
        self.sync()
    }

    fn check_health(&self) -> io::Result<()> {
        match &self.failure {
            Some(failure) => Err(io::Error::other(failure.clone())),
            None => Ok(()),
        }
    }

    fn sync(&mut self) -> io::Result<()> {
        let began = Instant::now();
        let result = self.file.flush().and_then(|()| {
            #[cfg(test)]
            if self.fail_sync {
                return Err(io::Error::other("injected file synchronization failure"));
            }
            self.file.sync()
        });
        let micros = u64::try_from(began.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.stats.sync_micros = self.stats.sync_micros.saturating_add(micros);
        if let Err(error) = result {
            self.stats.sync_errors = self.stats.sync_errors.saturating_add(1);
            return Err(self.fail("synchronize", error));
        }
        self.stats.sync_count = self.stats.sync_count.saturating_add(1);
        self.stats.unsynced_records = 0;
        Ok(())
    }

    fn fail(&mut self, step: &str, error: io::Error) -> io::Error {
        let message = format!("could not {step} AOF, restart required: {error}");
        self.stats.failed = true;
        self.failure = Some(message.clone());
        io::Error::new(error.kind(), message)
    }
}

struct CountWrites<'a, W> {
    inner: &'a mut W,
    size: &'a mut u64,
}

impl<W: Write> Write for CountWrites<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(bytes)?;
        *self.size = self.size.saturating_add(written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests;
