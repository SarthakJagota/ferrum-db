use ferrumdb::protocol::{
    Frame, IncrementalDecoder, MAX_ARRAY_DEPTH, MAX_ARRAY_ELEMENTS, MAX_BULK_SIZE, MAX_FRAME_NODES,
    MAX_FRAME_SIZE, MAX_LINE_LENGTH, ProtocolError, decode, encode,
};

fn fragmented<'a>(
    chunks: impl IntoIterator<Item = &'a [u8]>,
) -> Result<Option<(Frame, usize)>, ProtocolError> {
    let mut decoder = IncrementalDecoder::new();
    let mut total = 0;
    for chunk in chunks {
        let (used, value) = decoder.feed(chunk)?;
        assert!(used <= chunk.len());
        assert_eq!(used == 0, chunk.is_empty());
        total += used;
        if let Some(frame) = value {
            assert!(decoder.is_idle());
            decoder.finish()?;
            return Ok(Some((frame, total)));
        }
        assert_eq!(used, chunk.len());
    }
    Ok(None)
}

fn compare_splits(wire: &[u8]) {
    let reference = decode(wire);
    for split in 0..=wire.len() {
        let (a, b) = wire.split_at(split);
        assert_eq!(fragmented([a, b]), reference, "split {split} in {wire:?}");
    }
    for size in [1, 2, 3, 5, 7, 16, 63, 1024] {
        assert_eq!(
            fragmented(wire.chunks(size)),
            reference,
            "chunk size {size}"
        );
    }
}

#[test]
fn round_trips_at_every_split_and_chunk_size() {
    for frame in [
        Frame::SimpleString(String::new()),
        Frame::SimpleString("aé水🦀".into()),
        Frame::Error("ERR 错误".into()),
        Frame::Error(String::new()),
        Frame::Integer(0),
        Frame::Integer(42),
        Frame::Integer(-42),
        Frame::Integer(i64::MIN),
        Frame::Integer(i64::MAX),
        Frame::BulkString(Vec::new()),
        Frame::BulkString((0..=255).collect()),
        Frame::Array(Vec::new()),
        Frame::NullArray,
        Frame::NullBulkString,
        Frame::Array(vec![
            Frame::Integer(1),
            Frame::Array(vec![
                Frame::Array(vec![Frame::NullArray, Frame::NullBulkString]),
                Frame::Error("ERR".into()),
            ]),
            Frame::BulkString(b"\0\r\n\xff".to_vec()),
            Frame::SimpleString("done".into()),
        ]),
    ] {
        let mut wire = Vec::new();
        encode(&frame, &mut wire).unwrap();
        assert_eq!(decode(&wire), Ok(Some((frame, wire.len()))));
        compare_splits(&wire);
    }
}

#[test]
fn accepted_numeric_forms_and_partial_input_match_reference() {
    for wire in [
        &b":+42\r\n"[..],
        b":-0002\r\n",
        b"$0001\r\nx\r\n",
        b"*00\r\n",
        b"",
        b":-",
        b"$-",
        b"*1\r\n*2\r\n:1\r\n",
        b"+\xf0\x9f",
        b"$8\r\npartial",
    ] {
        compare_splits(wire);
    }
}

#[test]
fn malformed_frames_match_reference_at_every_split() {
    for wire in [
        &b"?invalid\r\n"[..],
        b"*1\r\n?",
        b":\r",
        b":+\r\n",
        b":a",
        b":-+1",
        b":1.5",
        b":9223372036854775808",
        b":-9223372036854775809\r\n",
        b"$+1",
        b"$-2\r\n",
        b"*-01",
        b"$-10",
        b"*-\r",
        b"*\r\n",
        b"$3\r\nabcXX",
        b"$0\r\n\r!",
        b"+a\n",
        b":1\rX",
        b"+\xff",
        b"-\xed\xa0",
        b"+\xc3\r",
        b"*2\r\n:0\r\n-\xf0\x9f\r\n",
        b"$16777217",
        b"*65537",
        b"*65536\r\n*65536",
    ] {
        assert!(decode(wire).is_err());
        compare_splits(wire);
    }
}

#[test]
fn arbitrary_byte_pairs_match_reference_acceptance_and_consumption() {
    for prefix in b"+-:$*" {
        for pair in 0..=u16::MAX {
            let [a, b] = pair.to_be_bytes();
            let wire = [*prefix, a, b, b'\r', b'\n'];
            let expected = decode(&wire);
            let actual = fragmented(wire.chunks(1));
            // Several defects can coexist. The streaming parser sees the earliest one.
            if expected.is_err() {
                assert!(actual.is_err(), "{wire:?}");
            } else {
                assert_eq!(actual, expected, "{wire:?}");
            }
        }
    }
}

#[test]
fn fragmented_bulk_leaves_pipeline_suffix_with_caller() {
    let mut decoder = IncrementalDecoder::default();
    assert_eq!(decoder.feed(b"$5\r\nhel"), Ok((7, None)));
    let tail = b"lo\r\n+OK\r\n";
    let (used, frame) = decoder.feed(tail).unwrap();
    assert_eq!(
        (used, frame),
        (4, Some(Frame::BulkString(b"hello".to_vec())))
    );
    assert_eq!(
        decoder.feed(&tail[used..]),
        Ok((5, Some(Frame::SimpleString("OK".into()))))
    );
}

#[test]
fn first_frame_stops_before_partial_or_malformed_tail() {
    let mut decoder = IncrementalDecoder::new();
    let wire = b":1\r\n*1\r\n$";
    assert_eq!(decoder.feed(wire), Ok((4, Some(Frame::Integer(1)))));
    assert_eq!(decoder.feed(&wire[4..]), Ok((5, None)));
    assert_eq!(
        decoder.feed(b"-1\r\n?"),
        Ok((4, Some(Frame::Array(vec![Frame::NullBulkString]))))
    );
    assert_eq!(
        decoder.feed(b"?"),
        Err(ProtocolError::InvalidTypePrefix(b'?'))
    );
}

#[test]
fn many_small_pipelined_frames() {
    let input = b":7\r\n".repeat(10_000);
    let mut decoder = IncrementalDecoder::new();
    let mut remaining = &input[..];
    for _ in 0..10_000 {
        let (used, value) = decoder.feed(remaining).unwrap();
        assert_eq!((used, value), (4, Some(Frame::Integer(7))));
        remaining = &remaining[used..];
    }
    assert!(remaining.is_empty());
    assert!(decoder.is_idle());
}

#[test]
fn empty_input_and_clean_eof() {
    let mut decoder = IncrementalDecoder::new();
    assert!(decoder.is_idle());
    assert_eq!(decoder.finish(), Ok(()));
    assert_eq!(decoder.feed(b""), Ok((0, None)));
    decoder.feed(b"+he").unwrap();
    assert!(!decoder.is_idle());
    assert_eq!(decoder.feed(b""), Ok((0, None)));
    assert_eq!(
        decoder.feed(b"y\r\n"),
        Ok((3, Some(Frame::SimpleString("hey".into()))))
    );
    assert_eq!(decoder.finish(), Ok(()));
}

#[test]
fn eof_in_every_incomplete_state_requires_reset() {
    for partial in [
        &b"+"[..],
        b"+\xe2",
        b"-ERR\r",
        b":-",
        b"*2\r",
        b"$3\r\n",
        b"$3\r\nab",
        b"$3\r\nabc",
        b"$3\r\nabc\r",
        b"*2\r\n:1\r\n",
        b"*1\r\n*1\r\n",
    ] {
        let mut decoder = IncrementalDecoder::new();
        assert_eq!(decoder.feed(partial), Ok((partial.len(), None)));
        assert!(!decoder.is_idle());
        assert_eq!(decoder.finish(), Err(ProtocolError::TruncatedFrame));
        assert_eq!(decoder.feed(b""), Err(ProtocolError::DecoderFailed));
        assert_eq!(decoder.finish(), Err(ProtocolError::DecoderFailed));
        decoder.reset();
        assert!(decoder.is_idle());
        assert_eq!(decoder.feed(b"*-1\r\n"), Ok((5, Some(Frame::NullArray))));
    }
}

#[test]
fn errors_are_sticky_and_reset_discards_incomplete_state() {
    let mut decoder = IncrementalDecoder::new();
    decoder.feed(b"*2\r\n+ok\r\n$5\r\nhel").unwrap();
    decoder.reset();
    assert_eq!(decoder.feed(b":0\r\n"), Ok((4, Some(Frame::Integer(0)))));
    assert_eq!(
        decoder.feed(b"?+OK\r\n"),
        Err(ProtocolError::InvalidTypePrefix(b'?'))
    );
    assert!(!decoder.is_idle());
    assert_eq!(decoder.feed(b":1\r\n"), Err(ProtocolError::DecoderFailed));
    decoder.reset();
    assert_eq!(decoder.feed(b":1\r\n"), Ok((4, Some(Frame::Integer(1)))));
}

#[test]
fn depth_boundary_allows_null_but_rejects_another_array() {
    let mut wire = b"*1\r\n".repeat(MAX_ARRAY_DEPTH);
    let end = wire.len();
    wire.extend_from_slice(b"*-1\r\n");
    assert_eq!(fragmented(wire.chunks(1)), decode(&wire));
    wire.truncate(end);
    wire.extend_from_slice(b"*0");
    assert_eq!(
        fragmented(wire.chunks(1)),
        Err(ProtocolError::NestingTooDeep)
    );
}

#[test]
fn line_limit_and_split_utf8_are_checked_before_crlf() {
    let mut decoder = IncrementalDecoder::new();
    let mut line = vec![b'+'];
    line.resize(MAX_LINE_LENGTH + 1, b'a');
    assert_eq!(decoder.feed(&line), Ok((line.len(), None)));
    assert_eq!(decoder.feed(b"x"), Err(ProtocolError::LineTooLong));
    decoder.reset();
    decoder.feed(&line[..MAX_LINE_LENGTH]).unwrap();
    assert_eq!(decoder.feed(b"\xc3"), Err(ProtocolError::LineTooLong));
}

#[test]
fn aggregate_node_budgets_reset_after_success_and_failure() {
    let mut wire = format!("*2\r\n*{MAX_ARRAY_ELEMENTS}\r\n").into_bytes();
    wire.extend_from_slice(&b"*-1\r\n".repeat(MAX_ARRAY_ELEMENTS));
    let remaining = MAX_FRAME_NODES - MAX_ARRAY_ELEMENTS - 3;
    let mut decoder = IncrementalDecoder::new();
    decoder.feed(&wire).unwrap();
    let over = format!("*{}", remaining + 1);
    assert_eq!(
        decoder.feed(over.as_bytes()),
        Err(ProtocolError::TooManyNodes)
    );
    decoder.reset();
    wire.extend_from_slice(format!("*{remaining}\r\n").as_bytes());
    wire.extend_from_slice(&b"$-1\r\n".repeat(remaining));
    for _ in 0..2 {
        let (used, frame) = decoder.feed(&wire).unwrap();
        assert_eq!(used, wire.len());
        assert_eq!(frame, decode(&wire).unwrap().map(|(frame, _)| frame));
    }
}

#[test]
fn large_fragmented_binary_bulk_preserves_all_bytes() {
    let data: Vec<u8> = (0..=255).cycle().take(1024 * 1024 + 23).collect();
    let frame = Frame::BulkString(data);
    let mut wire = Vec::new();
    encode(&frame, &mut wire).unwrap();
    assert_eq!(fragmented(wire.chunks(317)), Ok(Some((frame, wire.len()))));
}

fn feed_payload(decoder: &mut IncrementalDecoder, mut size: usize) {
    let block = [0xff; 8192];
    while size > 0 {
        let count = size.min(block.len());
        assert_eq!(decoder.feed(&block[..count]), Ok((count, None)));
        size -= count;
    }
}

#[test]
fn full_wire_limit_is_per_frame_and_rejects_impossible_declarations() {
    let mut decoder = IncrementalDecoder::new();
    // Both bulk sizes have eight digits. Account for both headers and delimiters.
    let header = format!("*2\r\n${MAX_BULK_SIZE}\r\n");
    let second = MAX_FRAME_SIZE - header.len() - MAX_BULK_SIZE - b"\r\n$00000000\r\n\r\n".len();
    for extra in [1, 0] {
        decoder.feed(header.as_bytes()).unwrap();
        feed_payload(&mut decoder, MAX_BULK_SIZE);
        decoder.feed(b"\r\n$").unwrap();
        let length = (second + extra).to_string();
        if extra == 1 {
            assert_eq!(
                decoder.feed(length.as_bytes()),
                Err(ProtocolError::FrameTooLarge)
            );
            decoder.reset();
            continue;
        }
        decoder.feed(length.as_bytes()).unwrap();
        decoder.feed(b"\r\n").unwrap();
        feed_payload(&mut decoder, second);
        let (used, frame) = decoder.feed(b"\r\n:3\r\n").unwrap();
        assert_eq!(used, 2);
        assert!(matches!(frame, Some(Frame::Array(items)) if items.len() == 2));
        assert_eq!(decoder.feed(b":3\r\n"), Ok((4, Some(Frame::Integer(3)))));
    }
}
