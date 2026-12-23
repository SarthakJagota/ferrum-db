use super::codec::{self, Batch};
use crate::storage::Store;
use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Write};
use std::path::PathBuf;

/// Synchronous per-record policy for the append-only file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FsyncPolicy {
    /// Request a file sync before acknowledging each mutation batch.
    #[default]
    Always,
    /// Leave per-record writeback to the OS. Sync at graceful shutdown.
    No,
}

impl FsyncPolicy {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::No => "no",
        }
    }
}

/// Opt-in journal configuration for a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AofConfig {
    pub path: PathBuf,
    pub policy: FsyncPolicy,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct PersistenceStats {
    pub policy: Option<FsyncPolicy>,
    pub size: u64,
    pub records_written: u64,
    pub write_errors: u64,
    pub sync_errors: u64,
    pub replayed_records: u64,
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
}

impl Aof<File> {
    #[cfg(test)]
    pub(crate) fn read_only_for_test(file: File) -> Self {
        Self {
            file,
            stats: PersistenceStats {
                policy: Some(FsyncPolicy::Always),
                ..PersistenceStats::default()
            },
            failure: None,
        }
    }

    pub(crate) fn open(config: AofConfig) -> io::Result<(Self, Store)> {
        let path = &config.path;
        Self::open_file(&config).map_err(|error| {
            io::Error::new(error.kind(), format!("AOF {}: {error}", path.display()))
        })
    }

    fn open_file(config: &AofConfig) -> io::Result<(Self, Store)> {
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&config.path)?;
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

        let mut store = Store::new();
        let (size, replayed_records) = if metadata.len() == 0 {
            file.write_all(codec::HEADER)?;
            if config.policy == FsyncPolicy::Always {
                file.sync_all()?;
            }
            (codec::HEADER.len() as u64, 0)
        } else {
            let mut reader = BufReader::new(&mut file);
            codec::read_header(&mut reader).map_err(|error| {
                io::Error::new(error.kind(), format!("invalid AOF header: {error}"))
            })?;
            let mut offset = codec::HEADER.len() as u64;
            let mut records = 0u64;
            while offset < metadata.len() {
                let record = (|| {
                    let wire = codec::read_frame(&mut reader, metadata.len() - offset)?;
                    let effects = codec::decode(&wire[4..wire.len() - 4])?;
                    store.replay_effects(effects)?;
                    Ok::<_, io::Error>(wire.len() as u64)
                })();
                offset += record.map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("invalid AOF record at byte {offset}: {error}"),
                    )
                })?;
                records += 1;
            }
            (offset, records)
        };
        store.finish_recovery().map_err(|error| {
            io::Error::other(format!("clock unavailable during AOF recovery: {error:?}"))
        })?;
        Ok((
            Self {
                file,
                stats: PersistenceStats {
                    policy: Some(config.policy),
                    size,
                    replayed_records,
                    ..PersistenceStats::default()
                },
                failure: None,
            },
            store,
        ))
    }
}

impl<F: JournalFile> Aof<F> {
    pub(crate) fn stats(&self) -> PersistenceStats {
        self.stats
    }

    pub(crate) fn append(&mut self, batch: Batch) -> io::Result<()> {
        if let Some(failure) = &self.failure {
            return Err(io::Error::other(failure.clone()));
        }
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

    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if let Some(failure) = &self.failure {
            return Err(io::Error::other(failure.clone()));
        }
        self.sync()
    }

    fn sync(&mut self) -> io::Result<()> {
        self.file.sync().map_err(|error| {
            self.stats.sync_errors = self.stats.sync_errors.saturating_add(1);
            self.fail("synchronize", error)
        })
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
