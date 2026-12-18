use std::{mem, str};

use super::decoder::{utf8_width, validate_prefix};
use super::{
    Frame, MAX_ARRAY_DEPTH, MAX_ARRAY_ELEMENTS, MAX_BULK_SIZE, MAX_FRAME_NODES, MAX_FRAME_SIZE,
    MAX_LINE_LENGTH, ProtocolError,
};

#[derive(Clone, Copy)]
enum State {
    Type,
    Line(u8),
    LineLf(u8),
    Bulk(usize),
    BulkCr,
    BulkLf,
    Failed,
}

struct PendingArray {
    expected: usize,
    items: Vec<Frame>,
}

/// A single RESP2 stream. Feed only new bytes and retain any unconsumed suffix.
pub struct IncrementalDecoder {
    state: State,
    line: Line,
    bulk: Vec<u8>,
    arrays: Vec<PendingArray>,
    // Excludes the minimum three bytes reserved for each pending sibling.
    bytes_left: usize,
    nodes_left: usize,
    #[cfg(test)]
    work: Work,
}

impl Default for IncrementalDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl IncrementalDecoder {
    pub fn new() -> Self {
        Self {
            state: State::Type,
            line: Line::default(),
            bulk: Vec::new(),
            arrays: Vec::new(),
            bytes_left: MAX_FRAME_SIZE,
            nodes_left: MAX_FRAME_NODES - 1,
            #[cfg(test)]
            work: Work::default(),
        }
    }

    /// Discard the partial frame, including its allocations and any failure.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// True only at a clean top-level frame boundary.
    pub fn is_idle(&self) -> bool {
        matches!(self.state, State::Type) && self.arrays.is_empty()
    }

    /// Check EOF. A truncated frame poisons the stream until reset.
    pub fn finish(&mut self) -> Result<(), ProtocolError> {
        if matches!(self.state, State::Failed) {
            return Err(ProtocolError::DecoderFailed);
        }
        if !self.is_idle() {
            self.state = State::Failed;
            return Err(ProtocolError::TruncatedFrame);
        }
        Ok(())
    }

    /// Consume up to one complete frame. Empty input returns (0, None).
    /// After any error, reset before supplying a new stream.
    pub fn feed(&mut self, input: &[u8]) -> Result<(usize, Option<Frame>), ProtocolError> {
        if matches!(self.state, State::Failed) {
            return Err(ProtocolError::DecoderFailed);
        }
        let result = self.parse(input);
        if result.is_err() {
            self.state = State::Failed;
        }
        result
    }

    fn parse(&mut self, mut input: &[u8]) -> Result<(usize, Option<Frame>), ProtocolError> {
        let supplied = input.len();
        while let Some((&byte, rest)) = input.split_first() {
            if let State::Bulk(remaining) = self.state {
                let count = remaining.min(input.len());
                self.spend(count)?;
                self.bulk.extend_from_slice(&input[..count]);
                input = &input[count..];
                self.state = if count == remaining {
                    State::BulkCr
                } else {
                    State::Bulk(remaining - count)
                };
                continue;
            }

            self.spend(1)?;
            input = rest;
            if let Some(value) = self.step(byte)? {
                self.state = State::Type;
                if let Some(root) = self.attach(value)? {
                    self.bytes_left = MAX_FRAME_SIZE;
                    self.nodes_left = MAX_FRAME_NODES - 1;
                    return Ok((supplied - input.len(), Some(root)));
                }
            }
        }
        Ok((supplied, None))
    }

    fn spend(&mut self, count: usize) -> Result<(), ProtocolError> {
        self.bytes_left = self
            .bytes_left
            .checked_sub(count)
            .ok_or(ProtocolError::FrameTooLarge)?;
        #[cfg(test)]
        {
            self.work.bytes += count;
        }
        Ok(())
    }

    fn step(&mut self, byte: u8) -> Result<Option<Frame>, ProtocolError> {
        match self.state {
            State::Type => {
                validate_prefix(byte)?;
                self.line = Line::default();
                self.state = State::Line(byte);
                self.check_room(byte)?;
            }
            State::Line(prefix) => match byte {
                b'\n' => return Err(ProtocolError::InvalidTerminator),
                b'\r' => {
                    self.line.check_complete(prefix)?;
                    self.state = State::LineLf(prefix);
                }
                _ => {
                    #[cfg(test)]
                    {
                        self.work.line_bytes += 1;
                    }
                    self.line.push(prefix, byte)?;
                    self.check_room(prefix)?;
                }
            },
            State::LineLf(prefix) if byte == b'\n' => return self.end_line(prefix),
            State::BulkCr if byte == b'\r' => self.state = State::BulkLf,
            State::BulkLf if byte == b'\n' => {
                return Ok(Some(Frame::BulkString(mem::take(&mut self.bulk))));
            }
            _ => return Err(ProtocolError::InvalidTerminator),
        }
        Ok(None)
    }

    // Each additional digit can only increase the required space. Check the
    // minimum legal completion even when the header has no terminator yet.
    fn check_room(&self, prefix: u8) -> Result<(), ProtocolError> {
        let after_line = self
            .bytes_left
            .checked_sub(2)
            .ok_or(ProtocolError::FrameTooLarge)?;
        let required = match prefix {
            b'+' | b'-' => self.line.missing_utf8(),
            b':' => usize::from(self.line.value.is_none()),
            b'$' | b'*' if self.line.value.is_none() => {
                // A null length is the shortest bulk, and the only array at max depth.
                if self.line.len == 0 && (prefix == b'$' || self.arrays.len() == MAX_ARRAY_DEPTH) {
                    2
                } else {
                    1
                }
            }
            _ if self.line.negative => 0,
            b'$' => {
                let size = self.line.length()?;
                if size > MAX_BULK_SIZE {
                    return Err(ProtocolError::BulkStringTooLarge);
                }
                size.checked_add(2).ok_or(ProtocolError::FrameTooLarge)?
            }
            _ => {
                let count = self.line.length()?;
                if self.arrays.len() >= MAX_ARRAY_DEPTH {
                    return Err(ProtocolError::NestingTooDeep);
                }
                if count > MAX_ARRAY_ELEMENTS {
                    return Err(ProtocolError::ArrayTooLarge);
                }
                if count > self.nodes_left {
                    return Err(ProtocolError::TooManyNodes);
                }
                count.checked_mul(3).ok_or(ProtocolError::FrameTooLarge)?
            }
        };
        if required > after_line {
            return Err(ProtocolError::FrameTooLarge);
        }
        Ok(())
    }

    fn end_line(&mut self, prefix: u8) -> Result<Option<Frame>, ProtocolError> {
        let value = match prefix {
            b'+' => Frame::SimpleString(mem::take(&mut self.line.text)),
            b'-' => Frame::Error(mem::take(&mut self.line.text)),
            b':' => Frame::Integer(self.line.value.ok_or(ProtocolError::InvalidInteger)?),
            b'$' if self.line.negative => Frame::NullBulkString,
            b'*' if self.line.negative => Frame::NullArray,
            b'$' => {
                let size = self.line.length()?;
                self.state = if size == 0 {
                    State::BulkCr
                } else {
                    State::Bulk(size)
                };
                return Ok(None);
            }
            _ => {
                let count = self.line.length()?;
                if count == 0 {
                    return Ok(Some(Frame::Array(Vec::new())));
                }
                self.nodes_left = self
                    .nodes_left
                    .checked_sub(count)
                    .ok_or(ProtocolError::TooManyNodes)?;
                let reserve = (count - 1)
                    .checked_mul(3)
                    .ok_or(ProtocolError::FrameTooLarge)?;
                self.bytes_left = self
                    .bytes_left
                    .checked_sub(reserve)
                    .ok_or(ProtocolError::FrameTooLarge)?;
                self.arrays.push(PendingArray {
                    expected: count,
                    items: Vec::new(),
                });
                self.state = State::Type;
                return Ok(None);
            }
        };
        Ok(Some(value))
    }

    fn attach(&mut self, mut value: Frame) -> Result<Option<Frame>, ProtocolError> {
        while let Some(parent) = self.arrays.last_mut() {
            parent.items.push(value);
            #[cfg(test)]
            {
                self.work.attachments += 1;
            }
            if parent.items.len() < parent.expected {
                // Release the three bytes reserved for the next child.
                self.bytes_left = self
                    .bytes_left
                    .checked_add(3)
                    .ok_or(ProtocolError::FrameTooLarge)?;
                return Ok(None);
            }
            value = Frame::Array(mem::take(&mut parent.items));
            self.arrays.pop();
        }
        Ok(Some(value))
    }
}

#[derive(Default)]
struct Line {
    len: usize,
    negative: bool,
    value: Option<i64>,
    text: String,
    pending: [u8; 4],
    pending_len: usize,
}

impl Line {
    fn push(&mut self, prefix: u8, byte: u8) -> Result<(), ProtocolError> {
        if self.len == MAX_LINE_LENGTH {
            return Err(ProtocolError::LineTooLong);
        }
        self.len += 1;
        if matches!(prefix, b'+' | b'-') {
            return self.push_text(byte);
        }

        let integer = prefix == b':';
        if self.len == 1 && (byte == b'-' || (integer && byte == b'+')) {
            self.negative = byte == b'-';
            return Ok(());
        }
        if !integer && self.negative && (self.len != 2 || byte != b'1') {
            return Err(ProtocolError::InvalidLength);
        }
        if !byte.is_ascii_digit() {
            return Err(if integer {
                ProtocolError::InvalidInteger
            } else {
                ProtocolError::InvalidLength
            });
        }
        // Accumulate a negative value directly so i64::MIN is representable.
        let digit = i64::from(byte - b'0');
        let signed = if self.negative { -digit } else { digit };
        let current = self.value.unwrap_or(0);
        let next = current
            .checked_mul(10)
            .and_then(|n| n.checked_add(signed))
            .ok_or(ProtocolError::InvalidInteger)?;
        self.value = Some(next);
        Ok(())
    }

    fn push_text(&mut self, byte: u8) -> Result<(), ProtocolError> {
        if self.pending_len == 0 && byte.is_ascii() {
            self.text.push(char::from(byte));
            return Ok(());
        }
        self.pending[self.pending_len] = byte;
        self.pending_len += 1;
        // Only the current code point can be incomplete. Never scan prior text.
        match str::from_utf8(&self.pending[..self.pending_len]) {
            Ok(character) => {
                self.text.push_str(character);
                self.pending_len = 0;
            }
            Err(error) if error.error_len().is_none() => {
                if self.missing_utf8() > MAX_LINE_LENGTH - self.len {
                    return Err(ProtocolError::LineTooLong);
                }
            }
            Err(_) => return Err(ProtocolError::InvalidUtf8),
        }
        Ok(())
    }

    fn missing_utf8(&self) -> usize {
        if self.pending_len == 0 {
            0
        } else {
            utf8_width(self.pending[0]) - self.pending_len
        }
    }

    fn check_complete(&self, prefix: u8) -> Result<(), ProtocolError> {
        match prefix {
            b'+' | b'-' if self.pending_len != 0 => Err(ProtocolError::InvalidUtf8),
            b':' if self.value.is_none() => Err(ProtocolError::InvalidInteger),
            b'$' | b'*' if self.value.is_none() => Err(ProtocolError::InvalidLength),
            _ => Ok(()),
        }
    }

    fn length(&self) -> Result<usize, ProtocolError> {
        let value = self.value.ok_or(ProtocolError::InvalidLength)?;
        usize::try_from(value).map_err(|_| ProtocolError::InvalidLength)
    }
}

#[cfg(test)]
#[derive(Default)]
struct Work {
    bytes: usize,
    line_bytes: usize,
    attachments: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytewise_array_attaches_each_child_once() {
        let mut decoder = IncrementalDecoder::new();
        let mut wire = format!("*{MAX_ARRAY_ELEMENTS}\r\n").into_bytes();
        let digits = wire.len() - 3;
        wire.extend_from_slice(&b":7\r\n".repeat(MAX_ARRAY_ELEMENTS));
        for (index, byte) in wire.iter().enumerate() {
            let (used, frame) = decoder.feed(std::slice::from_ref(byte)).unwrap();
            assert_eq!(used, 1);
            assert_eq!(frame.is_some(), index + 1 == wire.len());
            if let Some(Frame::Array(items)) = frame {
                assert_eq!(items.len(), MAX_ARRAY_ELEMENTS);
                assert!(items.iter().all(|value| *value == Frame::Integer(7)));
            }
        }
        assert_eq!(decoder.work.bytes, wire.len());
        assert_eq!(decoder.work.line_bytes, digits + MAX_ARRAY_ELEMENTS);
        assert_eq!(decoder.work.attachments, MAX_ARRAY_ELEMENTS);
    }

    #[test]
    fn bytewise_lines_process_each_byte_once() {
        let text = "🦀".repeat(MAX_LINE_LENGTH / 4);
        let mut decoder = IncrementalDecoder::new();
        for byte in format!("+{text}\r").bytes() {
            assert_eq!(decoder.feed(&[byte]), Ok((1, None)));
        }
        assert_eq!(
            decoder.feed(b"\n"),
            Ok((1, Some(Frame::SimpleString(text))))
        );
        assert_eq!(decoder.work.line_bytes, MAX_LINE_LENGTH);
        assert_eq!(decoder.work.bytes, MAX_LINE_LENGTH + 3);
        decoder.feed(b":").unwrap();
        for _ in 0..MAX_LINE_LENGTH {
            assert_eq!(decoder.feed(b"0"), Ok((1, None)));
        }
        assert_eq!(decoder.feed(b"\r\n"), Ok((2, Some(Frame::Integer(0)))));
        assert_eq!(decoder.work.line_bytes, 2 * MAX_LINE_LENGTH);
    }

    #[test]
    fn declarations_do_not_reserve_payloads_or_children() {
        let mut decoder = IncrementalDecoder::new();
        let input = format!("*{MAX_ARRAY_ELEMENTS}\r\n${MAX_BULK_SIZE}\r\n");
        assert_eq!(decoder.feed(input.as_bytes()), Ok((input.len(), None)));
        assert_eq!(decoder.arrays[0].items.capacity(), 0);
        assert_eq!(decoder.bulk.capacity(), 0);
        decoder.feed(&[1; 4096]).unwrap();
        decoder.reset();
        assert_eq!(decoder.bulk.capacity(), 0);
        assert_eq!(decoder.arrays.capacity(), 0);
        assert_eq!(decoder.bytes_left, MAX_FRAME_SIZE);
        assert_eq!(decoder.nodes_left, MAX_FRAME_NODES - 1);
    }

    #[test]
    fn fragmented_nested_headers_preserve_room_for_siblings() {
        let wire = b"*2\r\n*2\r\n$3\r\nabc\r\n+\r\n+\r\n";
        let mut decoder = IncrementalDecoder::new();
        decoder.bytes_left = wire.len() - 1;
        decoder.feed(b"*2\r\n*2\r\n$").unwrap();
        assert_eq!(decoder.feed(b"3"), Err(ProtocolError::FrameTooLarge));
        decoder.reset();
        decoder.bytes_left = wire.len();
        for byte in wire {
            decoder.feed(std::slice::from_ref(byte)).unwrap();
        }
        assert!(decoder.is_idle());
        assert_eq!(decoder.bytes_left, MAX_FRAME_SIZE);
        assert_eq!(decoder.nodes_left, MAX_FRAME_NODES - 1);
        assert_eq!(decoder.work.attachments, 4);
    }
}
