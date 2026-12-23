//! FerrumDB's append-only journal and snapshots.

mod aof;
pub(crate) mod codec;
mod files;
pub(crate) mod snapshot;
#[cfg(test)]
mod test_support;

pub(crate) use aof::{Aof, PersistenceStats};
pub use aof::{AofConfig, FsyncPolicy, RecoveryPolicy};

use crate::storage::Store;
use std::io;
use std::path::PathBuf;
use std::time::Instant;

/// Optional startup and administrative persistence configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersistenceConfig {
    pub aof: Option<AofConfig>,
    pub snapshot_file: Option<PathBuf>,
    pub restore_snapshot: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OperationStats {
    pub count: u64,
    pub last_ok: Option<bool>,
    pub duration_ms: u64,
    pub size: u64,
}

impl OperationStats {
    pub(crate) fn finish(&mut self, began: Instant, result: &io::Result<u64>) {
        self.last_ok = Some(result.is_ok());
        self.duration_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        if let Ok(size) = result {
            self.count = self.count.saturating_add(1);
            self.size = *size;
        }
    }
}

pub(crate) fn status(last_ok: Option<bool>) -> &'static str {
    match last_ok {
        Some(true) => "ok",
        Some(false) => "err",
        None => "n/a",
    }
}

fn image_time(store: &Store) -> io::Result<Option<u64>> {
    store.recovery_time().map_err(|error| {
        io::Error::other(format!(
            "clock unavailable during persistence operation: {error:?}"
        ))
    })
}
