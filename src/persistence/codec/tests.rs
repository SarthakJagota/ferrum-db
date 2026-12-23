use super::*;

fn encoded(effects: impl IntoIterator<Item = Effect<'static>>) -> Vec<u8> {
    let mut batch = Batch::default();
    for effect in effects {
        batch.push(effect);
    }
    batch.finish().unwrap()
}

#[test]
fn header_distinguishes_magic_version_and_short_file() {
    assert!(read_header(&mut HEADER.as_slice()).is_ok());
    let mut invalid = *HEADER;
    invalid[10] = 2;
    assert!(
        read_header(&mut invalid.as_slice())
            .unwrap_err()
            .to_string()
            .contains("version")
    );
    invalid[0] = 0;
    assert!(
        read_header(&mut invalid.as_slice())
            .unwrap_err()
            .to_string()
            .contains("magic")
    );
    assert!(read_header(&mut &HEADER[..11]).is_err());
}

#[test]
fn binary_batch_has_explicit_little_endian_lengths_and_deadline() {
    let deadline = NonZeroU64::new(0x0102_0304_0506_0708);
    let effects = [
        Effect::Put(b"\0\xff", b"\r\n\x80", deadline),
        Effect::Put(b"", b"", None),
        Effect::Deadline(b"\0\xff", None),
        Effect::Delete(b"\0\xff"),
    ];
    let wire = encoded([
        Effect::Put(b"\0\xff", b"\r\n\x80", deadline),
        Effect::Put(b"", b"", None),
        Effect::Deadline(b"\0\xff", None),
        Effect::Delete(b"\0\xff"),
    ]);
    assert_eq!(&wire[4..8], &4u32.to_le_bytes());
    assert_eq!(&wire[8..22], b"\x01\x02\0\0\0\0\xff\x03\0\0\0\r\n\x80");
    assert_eq!(&wire[22..30], &deadline.unwrap().get().to_le_bytes());
    assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    let read = read_frame(&mut wire.as_slice(), wire.len() as u64).unwrap();
    assert_eq!(decode(&read[4..read.len() - 4]).unwrap(), effects);
}

#[test]
fn maximum_stored_value_is_accepted_and_larger_values_are_rejected() {
    let mut large = vec![0xff; MAX_BULK];
    let mut batch = Batch::default();
    batch.push(Effect::Put(b"k", &large, None));
    let wire = batch.finish().unwrap();
    let read = read_frame(&mut wire.as_slice(), wire.len() as u64).unwrap();
    assert_eq!(
        decode(&read[4..read.len() - 4]).unwrap(),
        [Effect::Put(b"k", &large, None)]
    );
    large.push(0);
    let mut batch = Batch::default();
    batch.push(Effect::Put(b"k", &large, None));
    assert!(batch.finish().is_err());
}

#[test]
fn corrupt_and_truncated_lengths_fail_without_applying_partial_batches() {
    let wire = encoded([Effect::Delete(b"a"), Effect::Delete(b"b")]);
    for len in 0..wire.len() {
        assert!(read_frame(&mut &wire[..len], len as u64).is_err());
    }
    for length in [0u32, u32::MAX, MAX_PAYLOAD as u32 + 1] {
        assert!(read_frame(&mut length.to_le_bytes().as_slice(), u64::MAX).is_err());
    }
    let mut corrupt = wire.clone();
    corrupt[14] ^= 1;
    assert!(
        read_frame(&mut corrupt.as_slice(), corrupt.len() as u64)
            .unwrap_err()
            .to_string()
            .contains("checksum")
    );
    let payload = &wire[4..wire.len() - 4];
    let mut bad = payload.to_vec();
    bad[10] = 99; // Second effect type.
    assert!(
        decode(&bad)
            .unwrap_err()
            .to_string()
            .contains("effect type")
    );
    bad = payload.to_vec();
    bad[11..15].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode(&bad).is_err());
    bad = payload.to_vec();
    bad[..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(decode(&bad).is_err());
    bad = payload.to_vec();
    bad.push(0);
    assert!(decode(&bad).is_err());
}
