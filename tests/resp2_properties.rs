mod common;

use ferrumdb::protocol::{Frame, IncrementalDecoder, ProtocolError, decode, encode};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed, TestCaseResult};

fn config() -> ProptestConfig {
    ProptestConfig {
        rng_seed: RngSeed::Fixed(314159),
        failure_persistence: Some(Box::new(FileFailurePersistence::WithSource(
            "proptest-regressions",
        ))),
        ..ProptestConfig::default()
    }
}

fn encoded(frame: &Frame) -> Vec<u8> {
    let mut wire = Vec::new();
    encode(frame, &mut wire).unwrap();
    assert!(wire.len() <= common::WIRE_BYTES);
    wire
}

// Use encoder boundaries as an independent oracle for each incremental call.
// A chunk can end inside a value or hold several complete values.
fn check_chunks<'a>(
    frames: &[Frame],
    ends: &[usize],
    chunks: impl IntoIterator<Item = &'a [u8]>,
) -> TestCaseResult {
    let mut decoder = IncrementalDecoder::new();
    let mut index = 0;
    let mut total = 0;
    for mut chunk in chunks {
        while !chunk.is_empty() {
            prop_assert!(index < frames.len());
            let expected = (ends[index] - total).min(chunk.len());
            let (used, value) = decoder.feed(chunk)?;
            prop_assert_eq!(used, expected);
            prop_assert!(used > 0);
            total += used;
            chunk = &chunk[used..];
            if total == ends[index] {
                prop_assert_eq!(value.as_ref(), Some(&frames[index]));
                prop_assert!(decoder.is_idle());
                index += 1;
            } else {
                prop_assert_eq!(value, None);
                prop_assert!(!decoder.is_idle());
            }
        }
    }
    prop_assert_eq!(index, frames.len());
    prop_assert_eq!(Some(&total), ends.last());
    decoder.finish()?;
    Ok(())
}

fn uneven_chunks<'a>(mut input: &'a [u8], sizes: &'a [usize]) -> impl Iterator<Item = &'a [u8]> {
    sizes.iter().cycle().map_while(move |&size| {
        if input.is_empty() {
            return None;
        }
        let (chunk, tail) = input.split_at(size.min(input.len()));
        input = tail;
        Some(chunk)
    })
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn stateless_round_trip(frame in common::frame()) {
        let wire = encoded(&frame);
        prop_assert_eq!(decode(&wire)?, Some((frame, wire.len())));
    }

    #[test]
    fn decoders_agree_on_complete_frames(frame in common::frame()) {
        let wire = encoded(&frame);
        let mut decoder = IncrementalDecoder::new();
        let (used, value) = decoder.feed(&wire)?;
        prop_assert_eq!(used, wire.len());
        prop_assert_eq!(value.as_ref(), Some(&frame));
        prop_assert_eq!(value.map(|v| (v, used)), decode(&wire)?);
        prop_assert!(decoder.is_idle());
        decoder.finish()?;
    }

    #[test]
    fn fragmentation_independence(
        frame in common::nested_frame(),
        sizes in vec(1usize..=128, 1..=32),
        position in 0..common::WIRE_BYTES,
    ) {
        let wire = encoded(&frame);
        let frames = std::slice::from_ref(&frame);
        let ends = [wire.len()];
        check_chunks(frames, &ends, [&wire[..]])?;
        check_chunks(frames, &ends, wire.chunks(1))?;
        check_chunks(frames, &ends, wire.chunks(13))?;
        check_chunks(frames, &ends, uneven_chunks(&wire, &sizes))?;
        let (first, second) = wire.split_at(1 + position % (wire.len() - 1));
        check_chunks(frames, &ends, [first, second])?;
    }

    #[test]
    fn pipelines_preserve_order_and_boundaries(
        frames in vec(common::frame(), 2..=8),
        sizes in vec(1usize..=256, 1..=32),
    ) {
        let mut stream = Vec::new();
        let mut ends = Vec::new();
        for frame in &frames {
            let before = stream.len();
            encode(frame, &mut stream)?;
            prop_assert!(stream.len() - before <= common::WIRE_BYTES);
            ends.push(stream.len());
        }
        let mut offset = 0;
        for (expected, &end) in frames.iter().zip(&ends) {
            let Some((actual, used)) = decode(&stream[offset..])? else {
                return Err(TestCaseError::fail("missing pipelined frame"));
            };
            prop_assert_eq!(&actual, expected);
            prop_assert_eq!(used, end - offset);
            offset += used;
        }
        prop_assert_eq!(offset, stream.len());
        check_chunks(&frames, &ends, [&stream[..]])?;
        check_chunks(&frames, &ends, uneven_chunks(&stream, &sizes))?;
    }

    #[test]
    fn encoding_is_deterministic_and_appends(
        frame in common::frame(),
        prefix in vec(any::<u8>(), 1..=128),
    ) {
        let wire = encoded(&frame);
        let original = decode(&wire)?.map(|(value, _)| value);
        let mut output = prefix.clone();
        encode(&frame, &mut output)?;
        let (preserved, appended) = output.split_at(prefix.len());
        prop_assert_eq!(preserved, &prefix[..]);
        prop_assert_eq!(appended, &wire[..]);
        output.clear();
        encode(&frame, &mut output)?;
        prop_assert_eq!(output, wire);
        prop_assert_eq!(original.as_ref(), Some(&frame));
    }

    #[test]
    fn binary_payloads_survive_both_decoders(
        payload in common::binary(),
        sizes in vec(1usize..=97, 1..=24),
    ) {
        let header = format!("${}\r\n", payload.len());
        let expected = [header.as_bytes(), payload.as_slice(), b"\r\n"].concat();
        let frame = Frame::BulkString(payload);
        let wire = encoded(&frame);
        prop_assert_eq!(&wire, &expected);
        let decoded = decode(&wire)?;
        prop_assert_eq!(decoded.as_ref().map(|(value, n)| (value, *n)), Some((&frame, wire.len())));
        let frames = std::slice::from_ref(&frame);
        check_chunks(frames, &[wire.len()], [&wire[..]])?;
        check_chunks(frames, &[wire.len()], uneven_chunks(&wire, &sizes))?;
    }

    #[test]
    fn decoder_lifecycle(
        frame in common::frame(),
        next in common::frame(),
        position in 0..common::WIRE_BYTES,
    ) {
        let wire = encoded(&frame);
        let split = 1 + position % (wire.len() - 1);
        let (prefix, suffix) = wire.split_at(split);
        let mut decoder = IncrementalDecoder::new();
        decoder.finish()?;
        prop_assert_eq!(decoder.feed(prefix)?, (split, None));
        prop_assert_eq!(decoder.feed(b"")?, (0, None));
        prop_assert!(!decoder.is_idle());
        prop_assert_eq!(decoder.finish(), Err(ProtocolError::TruncatedFrame));
        prop_assert_eq!(decoder.feed(suffix), Err(ProtocolError::DecoderFailed));
        prop_assert_eq!(decoder.finish(), Err(ProtocolError::DecoderFailed));

        decoder.reset();
        prop_assert!(decoder.is_idle());
        prop_assert_eq!(decoder.feed(prefix)?, (split, None));
        decoder.reset();
        let fresh = encoded(&next);
        prop_assert_eq!(decoder.feed(&fresh)?, (fresh.len(), Some(next)));
        prop_assert_eq!(decoder.feed(b"")?, (0, None));
        prop_assert_eq!(decoder.feed(prefix)?, (split, None));
        prop_assert_eq!(decoder.feed(b"")?, (0, None));
        prop_assert_eq!(decoder.feed(suffix)?, (suffix.len(), Some(frame)));
        decoder.finish()?;
        decoder.reset();
        prop_assert!(decoder.is_idle());
        prop_assert_eq!(decoder.feed(&wire)?.0, wire.len());
        decoder.finish()?;
    }
}
