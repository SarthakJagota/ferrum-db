//! Execute complete RESP2 requests without depending on a socket.

use crate::protocol::Frame;

/// Consume the request so a message can move directly into its reply.
pub fn execute(request: Frame) -> Frame {
    let Frame::Array(items) = request else {
        return Frame::Error("ERR expected a command array".into());
    };
    let mut args = items.into_iter();
    let Some(Frame::BulkString(name)) = args.next() else {
        return Frame::Error("ERR expected a bulk string command name".into());
    };
    if !args
        .as_slice()
        .iter()
        .all(|arg| matches!(arg, Frame::BulkString(_)))
    {
        return Frame::Error("ERR arguments must be bulk strings".into());
    }

    if name.eq_ignore_ascii_case(b"PING") {
        match (args.next(), args.next()) {
            (None, _) => Frame::SimpleString("PONG".into()),
            (Some(message), None) => message,
            _ => Frame::Error("ERR wrong number of arguments for 'ping' command".into()),
        }
    } else if name.eq_ignore_ascii_case(b"ECHO") {
        match (args.next(), args.next()) {
            (Some(message), None) => message,
            _ => Frame::Error("ERR wrong number of arguments for 'echo' command".into()),
        }
    } else {
        // Never interpolate arbitrary command bytes into a single-line error.
        Frame::Error("ERR unknown command".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{decode, encode};

    fn bulk(bytes: &[u8]) -> Frame {
        Frame::BulkString(bytes.to_vec())
    }

    fn run(parts: &[&[u8]]) -> Frame {
        execute(Frame::Array(
            parts.iter().map(|bytes| bulk(bytes)).collect(),
        ))
    }

    fn assert_error(response: Frame, expected: &str) {
        assert_eq!(response, Frame::Error(expected.into()));
        let mut wire = Vec::new();
        encode(&response, &mut wire).unwrap();
        assert!(wire.len() <= 64);
        assert_eq!(decode(&wire), Ok(Some((response, wire.len()))));
    }

    #[test]
    fn ping_without_message_returns_simple_pong() {
        for name in [b"PING", b"ping", b"pInG"] {
            assert_eq!(run(&[name]), Frame::SimpleString("PONG".into()));
        }
    }

    #[test]
    fn ping_with_message_preserves_bulk_type_and_bytes() {
        for message in [b"hello".as_slice(), b"", b"\xff\0\r\n"] {
            assert_eq!(run(&[b"PING", message]), bulk(message));
        }
    }

    #[test]
    fn ping_rejects_extra_arguments() {
        assert_error(
            run(&[b"ping", b"a", b"b"]),
            "ERR wrong number of arguments for 'ping' command",
        );
    }

    #[test]
    fn echo_accepts_mixed_case_and_empty_messages() {
        assert_eq!(run(&[b"eChO", b"hello"]), bulk(b"hello"));
        assert_eq!(run(&[b"echo", b""]), bulk(b""));
    }

    #[test]
    fn echo_preserves_every_byte_and_embedded_crlf() {
        let mut bytes: Vec<u8> = (0..=255).collect();
        bytes.extend_from_slice(b"\r\n\0\xff");
        assert_eq!(run(&[b"ECHO", &bytes]), bulk(&bytes));
    }

    #[test]
    fn replies_reuse_the_owned_message_allocation() {
        for name in [b"PING", b"ECHO"] {
            let message = vec![42; 8192];
            let address = message.as_ptr();
            let request = Frame::Array(vec![bulk(name), Frame::BulkString(message)]);
            let Frame::BulkString(reply) = execute(request) else {
                panic!("expected a bulk reply");
            };
            assert_eq!(reply.as_ptr(), address);
        }
    }

    #[test]
    fn echo_requires_exactly_one_argument() {
        let error = "ERR wrong number of arguments for 'echo' command";
        assert_error(run(&[b"ECHO"]), error);
        assert_error(run(&[b"ECHO", b"a", b"b"]), error);
    }

    #[test]
    fn unknown_or_binary_names_cannot_inject_or_expand_error_replies() {
        for name in [
            b"UNKNOWN".as_slice(),
            b"",
            b"PING\0",
            b"\xff\r\n+OK",
            &[b'x'; 8192],
        ] {
            assert_error(run(&[name]), "ERR unknown command");
        }
    }

    #[test]
    fn rejects_non_array_requests() {
        for frame in [
            Frame::NullArray,
            Frame::NullBulkString,
            Frame::Integer(1),
            Frame::SimpleString("PING".into()),
            Frame::Error("oops".into()),
            bulk(b"PING"),
        ] {
            assert_error(execute(frame), "ERR expected a command array");
        }
    }

    #[test]
    fn requires_a_bulk_command_name() {
        for items in [
            vec![],
            vec![Frame::NullBulkString],
            vec![Frame::SimpleString("PING".into())],
        ] {
            assert_error(
                execute(Frame::Array(items)),
                "ERR expected a bulk string command name",
            );
        }
    }

    #[test]
    fn rejects_non_bulk_arguments() {
        for arg in [
            Frame::Integer(42),
            Frame::NullBulkString,
            Frame::NullArray,
            Frame::Array(vec![]),
            Frame::SimpleString("text".into()),
            Frame::Error("bad".into()),
        ] {
            let request = Frame::Array(vec![bulk(b"ECHO"), arg]);
            assert_error(execute(request), "ERR arguments must be bulk strings");
        }
    }
}
