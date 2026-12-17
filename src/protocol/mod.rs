//! RESP2 values and byte encoding, independent of the transport.

mod encoder;
mod frame;

pub use encoder::{MAX_ARRAY_DEPTH, encode};
pub use frame::Frame;
