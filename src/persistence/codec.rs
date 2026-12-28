//! Version 1 frames contain a complete command or maintenance batch.
use crate::protocol::Frame;
use crate::storage::Store;
use std::io::{self, Read, Write};
use std::num::NonZeroU64;

pub(super) const HEADER: &[u8; 12] = b"FERRUMAOF\0\x01\0";
const MAX_PAYLOAD: usize = 64 * 1024 * 1024;
const MAX_BULK: usize = crate::protocol::MAX_BULK_SIZE;
const MAX_EFFECTS: u32 = 131_072;

// Bound every possible effect of a request before it can touch the store.
// Every touched key can first cause a lazy delete. Single-key writes can
// then emit a maximum-sized value (including APPEND of an existing value).
pub(crate) fn fits_request(request: &Frame) -> bool {
    let Frame::Array(items) = request else {
        return true;
    };
    let Some((Frame::BulkString(command), args)) = items.split_first() else {
        return true;
    };
    let bulk_len = |arg: &Frame| match arg {
        Frame::BulkString(bytes) => bytes.len(),
        _ => 0,
    };
    let mut budget = MAX_PAYLOAD - 4;
    let mut reserve = |bytes| {
        if let Some(remaining) = budget.checked_sub(bytes) {
            budget = remaining;
            true
        } else {
            false
        }
    };
    if command.eq_ignore_ascii_case(b"MSET") {
        let (pairs, _) = args.as_chunks::<2>();
        pairs.len() <= MAX_EFFECTS as usize / 2
            && pairs.iter().all(|[key, value]| {
                let (key, value) = (bulk_len(key), bulk_len(value));
                key <= MAX_BULK && value <= MAX_BULK && reserve(22 + 2 * key + value)
            })
    } else if [b"DEL".as_slice(), b"EXISTS", b"MGET"]
        .iter()
        .any(|name| command.eq_ignore_ascii_case(name))
    {
        args.len() <= MAX_EFFECTS as usize
            && args
                .iter()
                .map(bulk_len)
                .all(|key| key <= MAX_BULK && reserve(5 + key))
    } else {
        // 4 bytes for the count, 5 for Delete and 17 for Put, plus
        // two maximum-sized keys and one maximum-sized value.
        args.first().is_none_or(|key| {
            let key = bulk_len(key);
            key <= MAX_BULK && reserve(22 + 2 * key + MAX_BULK)
        })
    }
}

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

/// Encoded size of one Put effect, or None on overflow.
pub(crate) fn put_size(key: usize, value: usize) -> Option<usize> {
    key.checked_add(value)?.checked_add(17)
}

impl Batch {
    pub(crate) fn can_add_removal(&self) -> bool {
        !self.invalid
            && self.count < MAX_EFFECTS
            && self.wire.len().max(8) <= MAX_PAYLOAD - MAX_BULK - 5
    }

    /// Whether a Delete fits while leaving room for effects still to come.
    pub(crate) fn can_add_delete(&self, key: usize, bytes: usize, effects: u32) -> bool {
        let payload = (self.wire.len().max(8) - 4)
            .checked_add(5 + key)
            .and_then(|size| size.checked_add(bytes));
        !self.invalid
            && key <= MAX_BULK
            && self
                .count
                .checked_add(effects)
                .is_some_and(|count| count < MAX_EFFECTS)
            && payload.is_some_and(|size| size <= MAX_PAYLOAD)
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
        // Size the usual one-effect frame once, with its prefix and checksum.
        self.wire.reserve(8 + bytes + 4);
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

#[derive(Default)]
pub(super) struct ImageStats {
    pub(super) keys: u64,
    pub(super) frames: u64,
    pub(super) bytes: u64,
}

// Stream a consistent state through bounded batches. Large individual puts
// get their own frame and are still subject to the regular AOF limits.
pub(super) fn write_image(
    out: &mut impl Write,
    header: &[u8],
    store: &Store,
    now: Option<u64>,
) -> io::Result<ImageStats> {
    const TARGET: usize = 1024 * 1024;
    let mut stats = ImageStats {
        bytes: header.len() as u64,
        ..ImageStats::default()
    };
    out.write_all(header)?;
    let mut batch = Batch::default();
    let mut flush = |batch: Batch| -> io::Result<()> {
        let wire = batch.finish()?;
        if !wire.is_empty() {
            out.write_all(&wire)?;
            stats.bytes += wire.len() as u64;
            stats.frames += 1;
        }
        Ok(())
    };
    let mut keys = 0u64;
    for (key, value, deadline) in store.live_entries(now) {
        if !batch.wire.is_empty() && batch.wire.len() + 17 + key.len() + value.len() > TARGET {
            flush(std::mem::take(&mut batch))?;
        }
        batch.push(Effect::Put(key, value, deadline));
        keys = keys
            .checked_add(1)
            .ok_or_else(|| invalid("too many persistence keys"))?;
    }
    flush(batch)?;
    stats.keys = keys;
    Ok(stats)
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
    if remaining < 4 {
        return Err(incomplete("truncated AOF record length prefix"));
    }
    let mut prefix = [0; 4];
    read_known_bytes(reader, &mut prefix)?;
    read_frame_after_prefix(reader, remaining, prefix)
}

pub(super) fn read_frame_after_prefix(
    reader: &mut impl Read,
    remaining: u64,
    prefix: [u8; 4],
) -> io::Result<Vec<u8>> {
    let length = usize::try_from(u32::from_le_bytes(prefix))
        .map_err(|_| invalid("AOF record length out of range"))?;
    if !(9..=MAX_PAYLOAD).contains(&length) {
        return Err(invalid("invalid AOF record length"));
    }
    let payload_end = 4 + length;
    if remaining < payload_end as u64 {
        return Err(incomplete("truncated AOF record payload"));
    }
    let wire_len = ((payload_end + 4) as u64).min(remaining) as usize;
    let mut wire = Vec::new();
    wire.try_reserve_exact(wire_len).map_err(io::Error::other)?;
    wire.resize(wire_len, 0);
    wire[..4].copy_from_slice(&prefix);
    read_known_bytes(reader, &mut wire[4..])?;
    let checksum = crc32(&wire[..payload_end]).to_le_bytes();
    if !checksum.starts_with(&wire[payload_end..]) {
        return Err(invalid("AOF record checksum mismatch"));
    }
    if wire_len < payload_end + 4 {
        // A complete payload should be structurally valid even when only
        // some (or none) of its checksum made it to the filesystem.
        decode(&wire[4..payload_end])?;
        return Err(incomplete("truncated AOF record checksum"));
    }
    Ok(wire)
}

fn incomplete(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, reason)
}

fn read_known_bytes(reader: &mut impl Read, bytes: &mut [u8]) -> io::Result<()> {
    reader.read_exact(bytes).map_err(|error| {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            invalid("AOF file length changed during recovery")
        } else {
            error
        }
    })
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
    let mut result = Vec::new();
    result
        .try_reserve_exact(count as usize)
        .map_err(io::Error::other)?;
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

// IEEE CRC-32 for accidental corruption detection. Table k holds the effect
// of a byte followed by k zero bytes, so eight lookups advance eight bytes.
const fn crc_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0; 256]; 8];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = (value >> 1) ^ if value & 1 == 0 { 0 } else { 0xedb8_8320 };
            bit += 1;
        }
        tables[0][index] = value;
        index += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut index = 0;
        while index < 256 {
            let value = tables[table - 1][index];
            tables[table][index] = tables[0][(value & 0xff) as usize] ^ (value >> 8);
            index += 1;
        }
        table += 1;
    }
    tables
}

pub(super) fn crc32(bytes: &[u8]) -> u32 {
    static TABLES: [[u32; 256]; 8] = crc_tables();
    let (blocks, tail) = bytes.as_chunks::<8>();
    let crc = blocks.iter().fold(!0u32, |crc, block| {
        let mixed = (u64::from_le_bytes(*block) ^ u64::from(crc)).to_le_bytes();
        // The first byte has the seven others behind it.
        mixed
            .iter()
            .zip(TABLES.iter().rev())
            .fold(0, |sum, (&byte, table)| sum ^ table[usize::from(byte)])
    });
    !tail.iter().fold(crc, |crc, &byte| {
        TABLES[0][usize::from(crc as u8 ^ byte)] ^ (crc >> 8)
    })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod hot_paths;
