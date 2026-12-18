use std::fmt;

use super::{
    MAX_ARRAY_DEPTH, MAX_ARRAY_ELEMENTS, MAX_BULK_SIZE, MAX_FRAME_NODES, MAX_FRAME_SIZE,
    MAX_LINE_LENGTH,
};

/// A malformed RESP2 frame or a FerrumDB decoding limit violation.
#[derive(Debug, PartialEq, Eq)]
pub enum ProtocolError {
    InvalidTypePrefix(u8),
    InvalidInteger,
    InvalidLength,
    InvalidTerminator,
    InvalidUtf8,
    NestingTooDeep,
    BulkStringTooLarge,
    ArrayTooLarge,
    FrameTooLarge,
    LineTooLong,
    TooManyNodes,
    TruncatedFrame,
    DecoderFailed,
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTypePrefix(byte) => write!(f, "unknown RESP2 prefix 0x{byte:02x}"),
            Self::InvalidInteger => f.write_str("expected a signed 64-bit decimal integer"),
            Self::InvalidLength => f.write_str("expected an unsigned decimal length or -1"),
            Self::InvalidTerminator => f.write_str("expected a CRLF terminator"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 in a simple string or error"),
            Self::NestingTooDeep => write!(f, "array nesting exceeds {MAX_ARRAY_DEPTH} levels"),
            Self::BulkStringTooLarge => write!(f, "bulk payload exceeds {MAX_BULK_SIZE} bytes"),
            Self::ArrayTooLarge => write!(f, "array exceeds {MAX_ARRAY_ELEMENTS} elements"),
            Self::FrameTooLarge => write!(f, "frame exceeds {MAX_FRAME_SIZE} wire bytes"),
            Self::LineTooLong => write!(f, "line exceeds {MAX_LINE_LENGTH} content bytes"),
            Self::TooManyNodes => write!(f, "frame exceeds {MAX_FRAME_NODES} values"),
            Self::TruncatedFrame => f.write_str("unexpected EOF within a RESP2 frame"),
            Self::DecoderFailed => f.write_str("reset the decoder after a protocol error"),
        }
    }
}

impl std::error::Error for ProtocolError {}
