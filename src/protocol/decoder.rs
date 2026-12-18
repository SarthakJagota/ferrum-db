use std::str;

use super::{
    Frame, MAX_ARRAY_DEPTH, MAX_ARRAY_ELEMENTS, MAX_BULK_SIZE, MAX_FRAME_NODES, MAX_FRAME_SIZE,
    MAX_LINE_LENGTH, ProtocolError,
};

/// Decode one RESP2 value and its wire length. Retain the entire input on
/// Ok(None) and retry with more bytes. Trailing frames are never consumed.
pub fn decode(input: &[u8]) -> Result<Option<(Frame, usize)>, ProtocolError> {
    decode_with_limit(input, MAX_FRAME_SIZE)
}

fn decode_with_limit(input: &[u8], limit: usize) -> Result<Option<(Frame, usize)>, ProtocolError> {
    let mut parser = Parser {
        input,
        pos: 0,
        nodes_left: MAX_FRAME_NODES - 1, // The root already occupies one slot.
    };
    let frame = parser.frame(0, limit)?;
    Ok(frame.map(|value| (value, parser.pos)))
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
    nodes_left: usize,
}

impl Parser<'_> {
    fn frame(&mut self, depth: usize, limit: usize) -> Result<Option<Frame>, ProtocolError> {
        let Some((&prefix, rest)) = self.input[self.pos..].split_first() else {
            return Ok(None);
        };
        validate_prefix(prefix)?;

        let len = rest
            .iter()
            .copied()
            .take(MAX_LINE_LENGTH + 1)
            .take_while(|&byte| byte != b'\r' && byte != b'\n')
            .count();
        if len > MAX_LINE_LENGTH {
            return Err(ProtocolError::LineTooLong);
        }
        let (line, tail) = rest.split_at(len);
        let complete = crlf(tail)?;
        // Project the full header size, including the prefix and both CRLF bytes.
        // Only a complete header can lead to another read at this position.
        let line_end = checked_end(self.pos, len, limit)?;
        self.pos = checked_end(line_end, 3, limit)?;

        match prefix {
            b'+' | b'-' => {
                let Some(text) = text_line(line, tail.is_empty(), limit - self.pos)? else {
                    return Ok(None);
                };
                Ok(complete.then(|| {
                    if prefix == b'+' {
                        Frame::SimpleString(text.to_owned())
                    } else {
                        Frame::Error(text.to_owned())
                    }
                }))
            }
            b':' => {
                if tail.is_empty() && matches!(line, b"" | b"+" | b"-") {
                    checked_end(self.pos, 1, limit)?;
                    return Ok(None);
                }
                let value = str::from_utf8(line)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .ok_or(ProtocolError::InvalidInteger)?;
                Ok(complete.then_some(Frame::Integer(value)))
            }
            _ => {
                if tail.is_empty() && matches!(line, b"" | b"-") {
                    // A null marker is the shortest legal bulk header. At the
                    // depth limit it is also the only legal array header.
                    let missing = if line.is_empty() && (prefix == b'$' || depth == MAX_ARRAY_DEPTH)
                    {
                        2
                    } else {
                        1
                    };
                    checked_end(self.pos, missing, limit)?;
                    return Ok(None);
                }
                if line == b"-1" {
                    return Ok(complete.then_some(if prefix == b'$' {
                        Frame::NullBulkString
                    } else {
                        Frame::NullArray
                    }));
                }
                let count = length(line)?;
                if prefix == b'$' {
                    self.bulk(count, complete, limit)
                } else {
                    self.array(count, complete, depth, limit)
                }
            }
        }
    }

    fn bulk(
        &mut self,
        size: usize,
        complete: bool,
        limit: usize,
    ) -> Result<Option<Frame>, ProtocolError> {
        if size > MAX_BULK_SIZE {
            return Err(ProtocolError::BulkStringTooLarge);
        }
        let end = checked_end(self.pos, size, limit)?;
        let next = checked_end(end, 2, limit)?;
        if !complete || end > self.input.len() || !crlf(&self.input[end..])? {
            return Ok(None);
        }
        let payload = self.input[self.pos..end].to_vec();
        self.pos = next;
        Ok(Some(Frame::BulkString(payload)))
    }

    fn array(
        &mut self,
        count: usize,
        complete: bool,
        depth: usize,
        limit: usize,
    ) -> Result<Option<Frame>, ProtocolError> {
        if depth >= MAX_ARRAY_DEPTH {
            return Err(ProtocolError::NestingTooDeep);
        }
        if count > MAX_ARRAY_ELEMENTS {
            return Err(ProtocolError::ArrayTooLarge);
        }
        // Charge all declared siblings now, but allocate only for decoded children.
        self.nodes_left = self
            .nodes_left
            .checked_sub(count)
            .ok_or(ProtocolError::TooManyNodes)?;
        // Even the shortest child (+ followed by CRLF) needs three bytes.
        let minimum = count.checked_mul(3).ok_or(ProtocolError::FrameTooLarge)?;
        let mut child_limit = limit
            .checked_sub(minimum)
            .ok_or(ProtocolError::FrameTooLarge)?;
        if self.pos > child_limit {
            return Err(ProtocolError::FrameTooLarge);
        }
        if !complete {
            return Ok(None);
        }

        let mut items = Vec::new();
        for _ in 0..count {
            child_limit = checked_end(child_limit, 3, limit)?;
            let Some(child) = self.frame(depth + 1, child_limit)? else {
                return Ok(None);
            };
            items.push(child);
        }
        Ok(Some(Frame::Array(items)))
    }
}

pub(super) fn validate_prefix(prefix: u8) -> Result<(), ProtocolError> {
    match prefix {
        b'+' | b'-' | b':' | b'$' | b'*' => Ok(()),
        _ => Err(ProtocolError::InvalidTypePrefix(prefix)),
    }
}

fn checked_end(start: usize, size: usize, limit: usize) -> Result<usize, ProtocolError> {
    start
        .checked_add(size)
        .filter(|&end| end <= limit)
        .ok_or(ProtocolError::FrameTooLarge)
}

fn crlf(bytes: &[u8]) -> Result<bool, ProtocolError> {
    match bytes {
        [] | [b'\r'] => Ok(false),
        [b'\r', b'\n', ..] => Ok(true),
        _ => Err(ProtocolError::InvalidTerminator),
    }
}

fn length(bytes: &[u8]) -> Result<usize, ProtocolError> {
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return Err(ProtocolError::InvalidLength);
    }
    str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or(ProtocolError::InvalidLength)
}

// Only called for a leading byte already identified as an incomplete UTF-8 sequence.
pub(super) fn utf8_width(lead: u8) -> usize {
    match lead {
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

fn text_line(line: &[u8], open: bool, available: usize) -> Result<Option<&str>, ProtocolError> {
    match str::from_utf8(line) {
        Ok(text) => Ok(Some(text)),
        Err(error) if open && error.error_len().is_none() => {
            // UTF-8 validation found a valid but truncated final code point.
            let start = error.valid_up_to();
            let width = utf8_width(line[start]);
            let end = start + width; // start is bounded by MAX_LINE_LENGTH.
            if end > MAX_LINE_LENGTH {
                return Err(ProtocolError::LineTooLong);
            }
            if end - line.len() > available {
                return Err(ProtocolError::FrameTooLarge);
            }
            Ok(None)
        }
        Err(_) => Err(ProtocolError::InvalidUtf8),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_limit_counts_only_the_first_frame_including_terminators() {
        // Use a small budget to exercise the production checks without a 32 MiB fixture.
        let first = b"*2\r\n$3\r\nabc\r\n+\r\n";
        let mut pipeline = first.to_vec();
        pipeline.extend_from_slice(b"?bad\r\n");
        let expected = Frame::Array(vec![
            Frame::BulkString(b"abc".to_vec()),
            Frame::SimpleString(String::new()),
        ]);
        assert_eq!(
            decode_with_limit(&pipeline, first.len()),
            Ok(Some((expected, first.len())))
        );
        assert_eq!(
            decode_with_limit(first, first.len() - 1),
            Err(ProtocolError::FrameTooLarge)
        );
        assert_eq!(
            decode_with_limit(b"*2\r\n$3\r\n", first.len() - 1),
            Err(ProtocolError::FrameTooLarge)
        );
    }

    #[test]
    fn partial_headers_must_have_room_to_finish() {
        for (prefix, minimum) in [
            (&b"+a"[..], 4),
            (b":-", 5),
            (b"$", 5),
            (b"$0", 6),
            (b"*", 4),
            (b"+\xf0", 7),
        ] {
            assert_eq!(decode_with_limit(prefix, minimum), Ok(None));
            assert_eq!(
                decode_with_limit(prefix, minimum - 1),
                Err(ProtocolError::FrameTooLarge)
            );
        }
    }
}
