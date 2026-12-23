//! FerrumDB's append-only journal. The codec has no filesystem dependencies.

mod aof;
pub(crate) mod codec;

pub(crate) use aof::{Aof, PersistenceStats};
pub use aof::{AofConfig, FsyncPolicy, RecoveryPolicy};
