//! Version 1 frames contain a complete command or maintenance batch.
use std::io::{self, Read};
use std::num::NonZeroU64;

pub(super) const HEADER: &[u8; 12] = b"FERRUMAOF\0\x01\0";
const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
const MAX_BULK: usize = crate::protocol::MAX_BULK_SIZE;
const MAX_EFFECTS: u32 = 131_072;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect<'a> {
    Put(&'a [u8], &'a [u8], Option<NonZeroU64>),
    Delete(&'a [u8]),
    Deadline(&'a [u8], Option<NonZeroU64>),
}

#[derive(Default)]
pub(crate) struct Batch {
    wire: Vec<u8>,
    count: u32,
    invalid: bool,
}

impl Batch {
    pub(crate) fn can_add_removal(&self) -> bool {
        !self.invalid
            && self.count < MAX_EFFECTS
            && self.wire.len().max(8) <= MAX_PAYLOAD - MAX_BULK - 5
    }

    pub(crate) fn push(&mut self, effect: Effect<'_>) {
        let (tag, key, value, deadline) = match effect {
            Effect::Put(key, value, deadline) => (1, key, Some(value), Some(deadline)),
            Effect::Delete(key) => (2, key, None, None),
            Effect::Deadline(key, deadline) => (3, key, None, Some(deadline)),
        };
        if self.invalid {
            return;
        }
        if key.len() > MAX_BULK || value.is_some_and(|v| v.len() > MAX_BULK) {
            self.invalid = true;
            return;
        }
        let bytes = 5 + key.len() + value.map_or(0, |v| 4 + v.len()) + deadline.map_or(0, |_| 8);
        if self.count == MAX_EFFECTS || self.wire.len().max(8) + bytes - 4 > MAX_PAYLOAD {
            self.invalid = true;
            return;
        }
        if self.wire.is_empty() {
            self.wire.resize(8, 0);
        }
        self.count += 1;
        self.wire.push(tag);
        let key_len = u32::try_from(key.len()).expect("bounded key length");
        self.wire.extend_from_slice(&key_len.to_le_bytes());
        self.wire.extend_from_slice(key);
        if let Some(value) = value {
            let value_len = u32::try_from(value.len()).expect("bounded value length");
            self.wire.extend_from_slice(&value_len.to_le_bytes());
            self.wire.extend_from_slice(value);
        }
        if let Some(deadline) = deadline {
            self.wire
                .extend_from_slice(&deadline.map_or(0, NonZeroU64::get).to_le_bytes());
        }
    }

    pub(super) fn finish(mut self) -> io::Result<Vec<u8>> {
        if self.invalid {
            return Err(invalid("AOF batch exceeds format limits"));
        }
        if self.count != 0 {
            let size = self.wire.len() - 4;
            let size =
                u32::try_from(size).map_err(|_| invalid("AOF payload length out of range"))?;
            self.wire[..4].copy_from_slice(&size.to_le_bytes());
            self.wire[4..8].copy_from_slice(&self.count.to_le_bytes());
            let checksum = crc32(&self.wire);
            self.wire.extend_from_slice(&checksum.to_le_bytes());
        }
        Ok(self.wire)
    }
}

pub(super) fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(super) fn read_header(reader: &mut impl Read) -> io::Result<()> {
    let mut header = [0; HEADER.len()];
    reader.read_exact(&mut header)?;
    if header[..10] != HEADER[..10] {
        return Err(invalid("invalid FerrumDB AOF magic"));
    }
    if header[10..] != HEADER[10..] {
        return Err(invalid("unsupported FerrumDB AOF version"));
    }
    Ok(())
}

// The caller knows the locked file's remaining length. Reject truncated and
// oversized frames before allocating a payload buffer.
pub(super) fn read_frame(reader: &mut impl Read, remaining: u64) -> io::Result<Vec<u8>> {
    if remaining < 8 {
        return Err(invalid("truncated AOF record"));
    }
    let mut prefix = [0; 4];
    reader.read_exact(&mut prefix)?;
    let length = usize::try_from(u32::from_le_bytes(prefix))
        .map_err(|_| invalid("AOF record length out of range"))?;
    if !(9..=MAX_PAYLOAD).contains(&length) {
        return Err(invalid("invalid AOF record length"));
    }
    if (length as u64) + 8 > remaining {
        return Err(invalid("truncated AOF record payload or checksum"));
    }
    let mut wire = vec![0; length + 8];
    wire[..4].copy_from_slice(&prefix);
    reader.read_exact(&mut wire[4..])?;
    let expected = u32::from_le_bytes(wire[4 + length..].try_into().expect("checksum width"));
    if crc32(&wire[..4 + length]) != expected {
        return Err(invalid("AOF record checksum mismatch"));
    }
    Ok(wire)
}

fn take<'a>(input: &mut &'a [u8], size: usize) -> io::Result<&'a [u8]> {
    let (field, rest) = input
        .split_at_checked(size)
        .ok_or_else(|| invalid("truncated AOF field"))?;
    *input = rest;
    Ok(field)
}

fn take_u32(input: &mut &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        take(input, 4)?.try_into().expect("u32 width"),
    ))
}

fn take_bytes<'a>(input: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let length =
        usize::try_from(take_u32(input)?).map_err(|_| invalid("AOF field length out of range"))?;
    if length > MAX_BULK {
        return Err(invalid("AOF key or value exceeds bulk limit"));
    }
    take(input, length)
}

fn take_deadline(input: &mut &[u8]) -> io::Result<Option<NonZeroU64>> {
    Ok(NonZeroU64::new(u64::from_le_bytes(
        take(input, 8)?.try_into().expect("u64 width"),
    )))
}

pub(super) fn decode(mut payload: &[u8]) -> io::Result<Vec<Effect<'_>>> {
    let count = take_u32(&mut payload)?;
    if !(1..=MAX_EFFECTS).contains(&count) || u64::from(count) > (payload.len() / 5) as u64 {
        return Err(invalid("invalid AOF effect count"));
    }
    let mut result = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let tag = take(&mut payload, 1)?[0];
        let key = take_bytes(&mut payload)?;
        let effect = match tag {
            1 => Effect::Put(key, take_bytes(&mut payload)?, take_deadline(&mut payload)?),
            2 => Effect::Delete(key),
            3 => Effect::Deadline(key, take_deadline(&mut payload)?),
            _ => return Err(invalid("unknown AOF effect type")),
        };
        result.push(effect);
    }
    if !payload.is_empty() {
        return Err(invalid("unexpected bytes after AOF effects"));
    }
    Ok(result)
}

// IEEE CRC-32 for accidental corruption detection.
const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ if value & 1 == 0 { 0 } else { 0xedb8_8320 };
            bit += 1;
        }
        table[index] = value;
        index += 1;
    }
    table
}

fn crc32(bytes: &[u8]) -> u32 {
    const TABLE: [u32; 256] = crc_table();
    !bytes.iter().fold(!0, |crc, &byte| {
        TABLE[((crc as u8) ^ byte) as usize] ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests;
