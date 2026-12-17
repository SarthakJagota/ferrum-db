use ferrumdb::protocol::{
    Frame, MAX_ARRAY_DEPTH, MAX_ARRAY_ELEMENTS, MAX_BULK_SIZE, MAX_FRAME_NODES, MAX_FRAME_SIZE,
    MAX_LINE_LENGTH, ProtocolError, decode, encode,
};

fn assert_frame(bytes: &[u8], expected: Frame) {
    assert_eq!(decode(bytes), Ok(Some((expected, bytes.len()))));
}

fn assert_invalid(inputs: &[&[u8]], expected: ProtocolError) {
    for input in inputs {
        assert_eq!(decode(input).unwrap_err(), expected, "{input:?}");
    }
}

#[test]
fn text_and_errors() {
    assert_frame(b"+OK\r\n", Frame::SimpleString("OK".into()));
    assert_frame(b"+\r\n", Frame::SimpleString(String::new()));
    assert_frame(b"-ERR missing\r\n", Frame::Error("ERR missing".into()));
    assert_frame("+café\r\n".as_bytes(), Frame::SimpleString("café".into()));
    assert_frame("-錯誤\r\n".as_bytes(), Frame::Error("錯誤".into()));
}

#[test]
fn signed_decimal_integers() {
    for (wire, value) in [
        (":42\r\n", 42),
        (":+42\r\n", 42),
        (":-42\r\n", -42),
        (":0\r\n", 0),
        (":-9223372036854775808\r\n", i64::MIN),
        (":9223372036854775807\r\n", i64::MAX),
    ] {
        assert_frame(wire.as_bytes(), Frame::Integer(value));
    }
}

#[test]
fn empty_and_null_are_distinct() {
    assert_frame(b"$0\r\n\r\n", Frame::BulkString(vec![]));
    assert_frame(b"$-1\r\n", Frame::NullBulkString);
    assert_frame(b"*0\r\n", Frame::Array(vec![]));
    assert_frame(b"*-1\r\n", Frame::NullArray);
}

#[test]
fn bulk_payload_is_counted_in_bytes() {
    assert_frame(
        b"$5\r\n\0\xff\r\n\x80\r\n",
        Frame::BulkString(vec![0, 255, 13, 10, 128]),
    );
    assert_frame(
        "$6\r\né🦀\r\n".as_bytes(),
        Frame::BulkString("é🦀".as_bytes().to_vec()),
    );
}

#[test]
fn mixed_nested_arrays() {
    assert_frame(
        b"*4\r\n+OK\r\n*2\r\n:-3\r\n$-1\r\n*-1\r\n$3\r\nkey\r\n",
        Frame::Array(vec![
            Frame::SimpleString("OK".into()),
            Frame::Array(vec![Frame::Integer(-3), Frame::NullBulkString]),
            Frame::NullArray,
            Frame::BulkString(b"key".to_vec()),
        ]),
    );
}

#[test]
fn partial_frames_need_more_input() {
    for bytes in [
        &b""[..],
        b"+",
        b"-",
        b":",
        b"*",
        b"$",
        b"+OK\r",
        b":123\r",
        b":+",
        b":-",
        b"$-",
        b"*-",
        b"$12",
        b"$5\r\nhel",
        b"$5\r\nhello\r",
        b"*2\r\n$3\r\nGET\r\n",
        b"*1\r\n*1\r\n+",
        b"+\xf0\x9f",
    ] {
        assert_eq!(decode(bytes), Ok(None), "{bytes:?}");
    }
}

#[test]
fn round_trip_and_every_proper_prefix() {
    for frame in [
        Frame::SimpleString("季節".into()),
        Frame::Error("ERR 🙂".into()),
        Frame::Integer(i64::MIN),
        Frame::Integer(i64::MAX),
        Frame::NullBulkString,
        Frame::NullArray,
        Frame::Array(vec![]),
        Frame::BulkString(vec![]),
        Frame::BulkString((0..=255).collect()),
        Frame::Array(vec![
            Frame::Array(vec![Frame::Integer(7), Frame::NullArray]),
            Frame::BulkString(b"\r\n\0\xff".to_vec()),
            Frame::SimpleString("done".into()),
        ]),
    ] {
        let mut bytes = Vec::new();
        encode(&frame, &mut bytes).unwrap();
        for end in 0..bytes.len() {
            assert_eq!(
                decode(&bytes[..end]),
                Ok(None),
                "split at {end} in {frame:?}"
            );
        }
        assert_frame(&bytes, frame);
    }
}

#[test]
fn invalid_prefixes_are_rejected_immediately() {
    for byte in 0..=255 {
        if !b"+-:$*".contains(&byte) {
            assert_eq!(decode(&[byte]), Err(ProtocolError::InvalidTypePrefix(byte)));
        }
    }
    assert_eq!(
        decode(b"*1\r\n?"),
        Err(ProtocolError::InvalidTypePrefix(b'?'))
    );
}

#[test]
fn invalid_integers_and_overflow() {
    assert_invalid(
        &[
            b":\r\n",
            b":+\r",
            b":-\r\n",
            b":abc",
            b":1.5\r\n",
            b": 3\r\n",
            b":--2",
            b":\xff",
            b":9223372036854775808",
            b":-9223372036854775809\r\n",
        ],
        ProtocolError::InvalidInteger,
    );
}

#[test]
fn only_minus_one_is_a_null_length() {
    assert_invalid(
        &[
            b"$-2",
            b"*-5\r\n",
            b"$-0",
            b"*-01",
            b"$-10",
            b"$+3",
            b"*\r\n",
            b"$-\r",
            b"* 2",
            b"$3x",
            b"$18446744073709551616\r\n",
            b"*\xff",
        ],
        ProtocolError::InvalidLength,
    );
}

#[test]
fn malformed_delimiters_are_not_incomplete() {
    assert_invalid(
        &[
            b"+OK\n",
            b"-ERR\rX",
            b":12\n",
            b"*1\r!",
            b"$3\r\nabcXX",
            b"$0\r\n\n",
            b"$3\r\nabc\rx",
            b"$1\r\nqX",
            b"*1\r\n+bad\n",
        ],
        ProtocolError::InvalidTerminator,
    );
}

#[test]
fn text_requires_valid_utf8_even_before_crlf() {
    assert_invalid(
        &[
            b"+\xff",
            b"-\x80\r\n",
            b"+\xc3\r",
            b"-\xf0\x9f\r\n",
            b"+\xe0\x80",
        ],
        ProtocolError::InvalidUtf8,
    );
}

#[test]
fn pipelined_frames_report_individual_lengths() {
    let mut input = &b":1\r\n*1\r\n+OK\r\n$3\r\nfoo\r\n"[..];
    for (frame, size) in [
        (Frame::Integer(1), 4),
        (Frame::Array(vec![Frame::SimpleString("OK".into())]), 9),
        (Frame::BulkString(b"foo".to_vec()), 9),
    ] {
        assert_eq!(decode(input), Ok(Some((frame, size))));
        input = &input[size..];
    }
    assert_eq!(decode(input), Ok(None));
}

#[test]
fn trailing_invalid_or_partial_input_is_untouched() {
    for tail in [&b"?bad"[..], b"$5\r\nhel", b"+\xff", b"\n"] {
        let mut input = b"+OK\r\n".to_vec();
        input.extend_from_slice(tail);
        assert_eq!(
            decode(&input),
            Ok(Some((Frame::SimpleString("OK".into()), 5)))
        );
        assert_eq!(&input[5..], tail);
    }
}

#[test]
fn line_content_boundary_excludes_prefix_and_crlf() {
    let mut bytes = vec![b'+'];
    bytes.resize(1 + MAX_LINE_LENGTH, b'a');
    assert_eq!(decode(&bytes), Ok(None));
    bytes.extend_from_slice(b"\r\n");
    assert_frame(&bytes, Frame::SimpleString("a".repeat(MAX_LINE_LENGTH)));
    bytes.truncate(1 + MAX_LINE_LENGTH);
    bytes.push(b'a');
    assert_eq!(decode(&bytes), Err(ProtocolError::LineTooLong));
    bytes.truncate(MAX_LINE_LENGTH);
    bytes.push(0xc3);
    assert_eq!(decode(&bytes), Err(ProtocolError::LineTooLong));
}

#[test]
fn bulk_size_boundary_and_oversized_declarations() {
    let mut wire = format!("${MAX_BULK_SIZE}\r\n").into_bytes();
    assert_eq!(decode(&wire), Ok(None));
    wire.reserve_exact(MAX_BULK_SIZE + 2);
    wire.resize(wire.len() + MAX_BULK_SIZE, 0xff);
    wire.extend_from_slice(b"\r\n");
    let Some((Frame::BulkString(data), consumed)) = decode(&wire).unwrap() else {
        panic!("expected a complete bulk string");
    };
    assert_eq!(consumed, wire.len());
    assert_eq!(data.len(), MAX_BULK_SIZE);
    assert!(data.iter().all(|&byte| byte == 0xff));
    let oversized = format!("${}", MAX_BULK_SIZE + 1);
    assert_eq!(
        decode(oversized.as_bytes()),
        Err(ProtocolError::BulkStringTooLarge)
    );
}

#[test]
fn arbitrary_byte_pairs_after_each_prefix_make_progress_or_stop() {
    for prefix in b"+-:$*" {
        for pair in 0..=u16::MAX {
            let [a, b] = pair.to_be_bytes();
            let input = [*prefix, a, b, b'\r', b'\n'];
            if let Ok(Some((_, consumed))) = decode(&input) {
                assert!((1..=input.len()).contains(&consumed));
            }
        }
    }
}

#[test]
fn array_element_boundary_and_incomplete_declaration() {
    let mut wire = format!("*{MAX_ARRAY_ELEMENTS}\r\n").into_bytes();
    assert_eq!(decode(&wire), Ok(None));
    wire.extend_from_slice(&b":0\r\n".repeat(MAX_ARRAY_ELEMENTS));
    let Some((Frame::Array(items), consumed)) = decode(&wire).unwrap() else {
        panic!("expected an array");
    };
    assert_eq!(consumed, wire.len());
    assert_eq!(items.len(), MAX_ARRAY_ELEMENTS);
    let oversized = format!("*{}\r\n", MAX_ARRAY_ELEMENTS + 1);
    assert_eq!(
        decode(oversized.as_bytes()),
        Err(ProtocolError::ArrayTooLarge)
    );
}

#[test]
fn depth_counts_arrays_but_not_null_arrays() {
    let mut wire = b"*1\r\n".repeat(MAX_ARRAY_DEPTH);
    let mut expected = Frame::NullArray;
    for _ in 0..MAX_ARRAY_DEPTH {
        expected = Frame::Array(vec![expected]);
    }
    wire.extend_from_slice(b"*-1\r\n");
    assert_frame(&wire, expected);
    wire.truncate(MAX_ARRAY_DEPTH * 4);
    wire.extend_from_slice(b"*0\r\n");
    assert_eq!(decode(&wire), Err(ProtocolError::NestingTooDeep));
}

#[test]
fn declared_siblings_and_nested_children_share_the_node_limit() {
    // Root, two child arrays, and their null elements.
    let first = MAX_ARRAY_ELEMENTS;
    let second = MAX_FRAME_NODES - 3 - first;
    let mut wire = format!("*2\r\n*{first}\r\n").into_bytes();
    wire.extend_from_slice(&b"*-1\r\n".repeat(first));
    let split = wire.len();
    wire.extend_from_slice(format!("*{second}\r\n").as_bytes());
    wire.extend_from_slice(&b"$-1\r\n".repeat(second));
    let (_, consumed) = decode(&wire).unwrap().unwrap();
    assert_eq!(consumed, wire.len());
    wire.truncate(split);
    wire.extend_from_slice(format!("*{}\r\n", second + 1).as_bytes());
    assert_eq!(decode(&wire), Err(ProtocolError::TooManyNodes));
    assert_eq!(
        decode(b"*65536\r\n*65536\r\n"),
        Err(ProtocolError::TooManyNodes)
    );
}

#[test]
fn production_limits_match_documented_sizes() {
    assert_eq!(MAX_FRAME_SIZE, 32 * 1024 * 1024);
    assert_eq!(MAX_BULK_SIZE, 16 * 1024 * 1024);
    assert_eq!(MAX_LINE_LENGTH, 64 * 1024);
    assert_eq!(MAX_FRAME_NODES, 100_000);
    assert_eq!(MAX_ARRAY_ELEMENTS, 65_536);
    assert_eq!(MAX_ARRAY_DEPTH, 64);
}
