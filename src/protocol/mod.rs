//! RESP2 values and byte encoding/decoding, independent of the transport.

mod decoder;
mod encoder;
mod error;
mod frame;
mod incremental;

pub use decoder::decode;
pub(crate) use encoder::bulk_array_size;
pub use encoder::{MAX_ARRAY_DEPTH, encode};
pub use error::ProtocolError;
pub use frame::Frame;
pub use incremental::IncrementalDecoder;

/// Maximum bytes in a decoded bulk payload.
pub const MAX_BULK_SIZE: usize = 16 * 1024 * 1024;
/// Maximum direct children of any one array.
pub const MAX_ARRAY_ELEMENTS: usize = 65_536;
/// Maximum wire bytes in one top-level frame, including all delimiters.
pub const MAX_FRAME_SIZE: usize = 32 * 1024 * 1024;
/// Maximum bytes between a type prefix and its first CRLF.
pub const MAX_LINE_LENGTH: usize = 64 * 1024;
/// Maximum total values in one frame, including its root and all nulls.
pub const MAX_FRAME_NODES: usize = 100_000;
