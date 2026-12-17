use std::io::{self, ErrorKind, Write};

use super::Frame;

/// Maximum number of arrays along one path. A root array counts as one.
/// Empty arrays count, while null arrays and other leaves add no depth.
pub const MAX_ARRAY_DEPTH: usize = 64;

/// Append one RESP2 frame, preserving the buffer on validation failure.
///
/// Returns an invalid-input error for CR or LF in a simple string or error
/// message, or for arrays nested beyond the depth limit.
pub fn encode(frame: &Frame, output: &mut Vec<u8>) -> io::Result<()> {
    validate(frame, 0)?;
    write_frame(frame, output)
}

fn validate(frame: &Frame, depth: usize) -> io::Result<()> {
    match frame {
        Frame::SimpleString(text) if text.contains(['\r', '\n']) => {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "RESP2 simple strings cannot contain CR or LF",
            ));
        }
        Frame::Error(message) if message.contains(['\r', '\n']) => {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "RESP2 error messages cannot contain CR or LF",
            ));
        }
        Frame::Array(items) => {
            if depth >= MAX_ARRAY_DEPTH {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("RESP2 array nesting exceeds {MAX_ARRAY_DEPTH} levels"),
                ));
            }
            for item in items {
                validate(item, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn write_frame(frame: &Frame, output: &mut Vec<u8>) -> io::Result<()> {
    match frame {
        Frame::SimpleString(text) => write!(output, "+{text}\r\n")?,
        Frame::Error(message) => write!(output, "-{message}\r\n")?,
        Frame::Integer(value) => write!(output, ":{value}\r\n")?,
        Frame::BulkString(bytes) => {
            write!(output, "${}\r\n", bytes.len())?;
            output.extend_from_slice(bytes);
            output.extend_from_slice(b"\r\n");
        }
        Frame::Array(items) => {
            write!(output, "*{}\r\n", items.len())?;
            for item in items {
                write_frame(item, output)?;
            }
        }
        Frame::NullBulkString => output.extend_from_slice(b"$-1\r\n"),
        Frame::NullArray => output.extend_from_slice(b"*-1\r\n"),
    }
    Ok(())
}
