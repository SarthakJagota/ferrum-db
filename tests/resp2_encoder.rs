use std::io::ErrorKind;

use ferrumdb::protocol::{Frame, MAX_ARRAY_DEPTH, encode};

fn assert_encoded(frame: Frame, expected: &[u8]) {
    let mut output = Vec::new();
    encode(&frame, &mut output).unwrap();
    assert_eq!(output, expected);
}

fn assert_rejected(frame: Frame, reason: &str) {
    let mut output = b"+prior\r\n".to_vec();
    let capacity = output.capacity();
    let error = encode(&frame, &mut output).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.to_string().contains(reason), "{error}");
    assert_eq!(output, b"+prior\r\n");
    assert_eq!(output.capacity(), capacity);
}

#[test]
fn simple_strings() {
    assert_encoded(Frame::SimpleString("OK".into()), b"+OK\r\n");
    assert_encoded(Frame::SimpleString(String::new()), b"+\r\n");
}

#[test]
fn error_message() {
    assert_encoded(
        Frame::Error("ERR unknown command".into()),
        b"-ERR unknown command\r\n",
    );
}

#[test]
fn signed_integers() {
    assert_encoded(Frame::Integer(42), b":42\r\n");
    assert_encoded(Frame::Integer(-42), b":-42\r\n");
    assert_encoded(Frame::Integer(0), b":0\r\n");
}

#[test]
fn integer_bounds() {
    assert_encoded(Frame::Integer(i64::MIN), b":-9223372036854775808\r\n");
    assert_encoded(Frame::Integer(i64::MAX), b":9223372036854775807\r\n");
}

#[test]
fn bulk_strings_distinguish_empty_and_null() {
    assert_encoded(Frame::BulkString(b"hello".to_vec()), b"$5\r\nhello\r\n");
    assert_encoded(Frame::BulkString(vec![]), b"$0\r\n\r\n");
    assert_encoded(Frame::NullBulkString, b"$-1\r\n");
}

#[test]
fn binary_bulk_string_preserves_crlf_null_and_invalid_utf8() {
    assert_encoded(
        Frame::BulkString(vec![0, 255, 13, 10, 128]),
        b"$5\r\n\x00\xff\r\n\x80\r\n",
    );
}

#[test]
fn unicode_length_counts_bytes() {
    assert_encoded(
        Frame::BulkString("é🦀".as_bytes().to_vec()),
        b"$6\r\n\xc3\xa9\xf0\x9f\xa6\x80\r\n",
    );
}

#[test]
fn large_bulk_string() {
    let payload = vec![0xa5; 1_048_576];
    let mut expected = b"$1048576\r\n".to_vec();
    expected.extend_from_slice(&payload);
    expected.extend_from_slice(b"\r\n");
    assert_encoded(Frame::BulkString(payload), &expected);
}

#[test]
fn arrays_distinguish_empty_and_null() {
    assert_encoded(Frame::Array(vec![]), b"*0\r\n");
    assert_encoded(Frame::NullArray, b"*-1\r\n");
}

#[test]
fn array_of_bulk_strings() {
    let frame = Frame::Array(vec![
        Frame::BulkString(b"GET".to_vec()),
        Frame::BulkString(b"key".to_vec()),
    ]);
    assert_encoded(frame, b"*2\r\n$3\r\nGET\r\n$3\r\nkey\r\n");
}

#[test]
fn nested_mixed_arrays_preserve_order() {
    let frame = Frame::Array(vec![
        Frame::SimpleString("OK".into()),
        Frame::Array(vec![Frame::Integer(-1), Frame::NullBulkString]),
        Frame::Error("ERR".into()),
        Frame::NullArray,
    ]);
    assert_encoded(frame, b"*4\r\n+OK\r\n*2\r\n:-1\r\n$-1\r\n-ERR\r\n*-1\r\n");
}

#[test]
fn rejects_line_breaks_in_simple_strings() {
    for text in ["a\rb", "a\nb", "a\r\nb"] {
        assert_rejected(Frame::SimpleString(text.into()), "simple strings");
    }
}

#[test]
fn rejects_line_breaks_in_errors() {
    for text in ["ERR\r", "\nERR", "ERR\r\n+OK"] {
        assert_rejected(Frame::Error(text.into()), "error messages");
    }
}

#[test]
fn nested_failure_preserves_existing_buffer() {
    let invalid = Frame::Array(vec![
        Frame::BulkString(vec![42; 4096]),
        Frame::Array(vec![Frame::Integer(1), Frame::Error("bad\nline".into())]),
    ]);
    assert_rejected(invalid, "error messages");
}

fn nested(mut leaf: Frame, levels: usize) -> Frame {
    for _ in 0..levels {
        leaf = Frame::Array(vec![leaf]);
    }
    leaf
}

#[test]
fn accepts_maximum_depth_with_leaf_values() {
    let mut expected = b"*1\r\n".repeat(MAX_ARRAY_DEPTH);
    expected.extend_from_slice(b"*-1\r\n");
    assert_encoded(nested(Frame::NullArray, MAX_ARRAY_DEPTH), &expected);
}

#[test]
fn rejects_one_extra_array_even_if_empty() {
    let frame = nested(Frame::Array(vec![]), MAX_ARRAY_DEPTH);
    assert_rejected(frame, "nesting");
}

#[test]
fn appends_and_reuses_output_storage() {
    let mut output = Vec::with_capacity(64);
    let capacity = output.capacity();
    let frame = Frame::Integer(7);
    encode(&frame, &mut output).unwrap();
    encode(&Frame::NullArray, &mut output).unwrap();
    assert_eq!(output, b":7\r\n*-1\r\n");

    output.clear();
    encode(&frame, &mut output).unwrap();
    assert_eq!(output, b":7\r\n");
    assert_eq!(output.capacity(), capacity);
}
