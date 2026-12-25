//! Version 1 snapshots use Put-only journal frames and a mandatory footer.
use super::{codec, files};
use crate::storage::Store;
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

const HEADER: &[u8; 12] = b"FERRUMSNP\0\x01\0";
const FOOTER_SIZE: usize = 16;

pub(crate) fn save(path: &Path, store: &Store) -> io::Result<u64> {
    save_with(
        path,
        store,
        |file| {
            file.flush()?;
            file.sync_all()
        },
        |from, to| std::fs::rename(from, to),
    )
}

fn save_with(
    path: &Path,
    store: &Store,
    sync: impl FnOnce(&mut File) -> io::Result<()>,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<u64> {
    let path = files::resolved_path(path)?;
    // Reject an unrelated file before creating a snapshot sidecar beside it.
    // Repeat the check after locking to cover concurrent publishers.
    validate_destination(&path)?;
    let _lock = files::lock_path(&path)?;
    validate_destination(&path)?;
    let now = super::image_time(store)?;
    let (mut staged, mut file) = files::StagedFile::create(&path)?;
    let size = encode(&mut file, store, now)?;
    sync(&mut file)?;
    drop(file);
    staged.replace_with(&path, rename)?;
    files::sync_parent(&path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("snapshot published but parent sync failed: {error}"),
        )
    })?;
    Ok(size)
}

fn validate_destination(path: &Path) -> io::Result<()> {
    if files::existing_file(path)? {
        read_header(&mut File::open(path)?)?;
    }
    Ok(())
}

fn encode(out: &mut impl Write, store: &Store, now: Option<u64>) -> io::Result<u64> {
    let stats = codec::write_image(out, HEADER, store, now)?;
    let mut footer = [0; FOOTER_SIZE];
    footer[4..12].copy_from_slice(&stats.keys.to_le_bytes());
    let checksum = codec::crc32(&footer[..12]);
    footer[12..].copy_from_slice(&checksum.to_le_bytes());
    out.write_all(&footer)?;
    Ok(stats.bytes + FOOTER_SIZE as u64)
}

fn read_header(input: &mut impl Read) -> io::Result<()> {
    let mut header = [0; HEADER.len()];
    input.read_exact(&mut header)?;
    if header[..10] != HEADER[..10] {
        return Err(codec::invalid("invalid FerrumDB snapshot magic"));
    }
    if header[10..] != HEADER[10..] {
        return Err(codec::invalid("unsupported FerrumDB snapshot version"));
    }
    Ok(())
}

pub(crate) fn load(path: &Path) -> io::Result<Store> {
    let restore = || {
        let path = files::resolved_path(path)?;
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut store = Store::new();
        decode(&mut BufReader::new(file), size, &mut store)?;
        let now = super::image_time(&store)?;
        store.discard_image_expirations(now);
        store.reset_recovery_events();
        Ok::<_, io::Error>(store)
    };
    restore().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("snapshot {}: {error}", path.display()),
        )
    })
}

fn decode(input: &mut impl Read, len: u64, store: &mut Store) -> io::Result<()> {
    read_header(input)?;
    let mut offset = HEADER.len() as u64;
    loop {
        let mut prefix = [0; 4];
        input.read_exact(&mut prefix).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("snapshot missing complete frame or footer at byte {offset}: {error}"),
            )
        })?;
        if prefix == [0; 4] {
            if len.checked_sub(offset) != Some(FOOTER_SIZE as u64) {
                return Err(codec::invalid(
                    "invalid snapshot footer length or trailing bytes",
                ));
            }
            let mut footer = [0; FOOTER_SIZE];
            input.read_exact(&mut footer[4..])?;
            let count = u64::from_le_bytes(footer[4..12].try_into().expect("count width"));
            if footer[12..] != codec::crc32(&footer[..12]).to_le_bytes() {
                return Err(codec::invalid("snapshot footer checksum mismatch"));
            }
            if count != store.len() as u64 {
                return Err(codec::invalid("snapshot key count mismatch"));
            }
            return Ok(());
        }
        let remaining = len
            .checked_sub(offset)
            .ok_or_else(|| codec::invalid("snapshot size changed"))?;
        let wire = codec::read_frame_after_prefix(input, remaining, prefix)?;
        let effects = codec::decode(&wire[4..wire.len() - 4])?;
        store.replay_snapshot_effects(effects)?;
        offset += wire.len() as u64;
    }
}

#[cfg(test)]
mod tests;
