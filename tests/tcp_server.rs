use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::Duration;

use ferrumdb::server;

const TIMEOUT: Duration = Duration::from_secs(5);

fn set_timeouts(stream: &TcpStream) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
}

fn with_server<const N: usize>(exercise: impl FnOnce([TcpStream; N])) {
    let listener = server::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    // Queue every connection before spawning so accept never waits for a missing client.
    let clients = std::array::from_fn(|_| {
        let stream = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
        set_timeouts(&stream);
        stream
    });

    listener.set_nonblocking(true).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            let incoming = listener
                .incoming()
                .take(N)
                .map(|connection| connection.inspect(set_timeouts));
            server::serve(incoming).unwrap();
        });
        exercise(clients);
    });
}

const PING: &[u8] = b"*1\r\n$4\r\nPING\r\n";
const PONG: &[u8] = b"+PONG\r\n";
const ECHO: &[u8] = b"*2\r\n$4\r\nECHO\r\n$5\r\nhello\r\n";
const HELLO: &[u8] = b"$5\r\nhello\r\n";

fn read_reply(client: &mut TcpStream, expected: &[u8]) {
    let mut received = vec![0; expected.len()];
    client.read_exact(&mut received).unwrap();
    assert_eq!(received, expected);
}

fn exchange(client: &mut TcpStream, request: &[u8], expected: &[u8]) {
    client.write_all(request).unwrap();
    read_reply(client, expected);
}

fn assert_eof(client: &mut TcpStream) {
    assert_eq!(client.read(&mut [0]).unwrap(), 0);
}

#[test]
fn ping_and_echo_return_exact_resp2_frames() {
    with_server(|[mut client]| {
        exchange(&mut client, PING, PONG);
        exchange(&mut client, b"*2\r\n$4\r\npInG\r\n$5\r\nhello\r\n", HELLO);
        exchange(&mut client, ECHO, HELLO);
        exchange(
            &mut client,
            b"*2\r\n$4\r\necho\r\n$0\r\n\r\n",
            b"$0\r\n\r\n",
        );
    });
}

#[test]
fn supports_multiple_exchanges_on_one_connection() {
    with_server(|[mut client]| {
        for _ in 0..3 {
            exchange(&mut client, PING, PONG);
            exchange(&mut client, ECHO, HELLO);
        }
    });
}

#[test]
fn preserves_invalid_utf8_and_null_bytes() {
    with_server(|[mut client]| {
        let bulk = b"$10\r\n\x00\xff\xfe\x80abc\x00\r\n\r\n";
        for prefix in [b"*2\r\n$4\r\nECHO\r\n", b"*2\r\n$4\r\nPING\r\n"] {
            exchange(&mut client, &[prefix.as_slice(), bulk].concat(), bulk);
        }
    });
}

#[test]
fn echoes_a_large_payload_across_many_reads() {
    with_server(|[mut client]| {
        let payload: Vec<u8> = (0..=255).cycle().take(1024 * 1024 + 37).collect();
        let header = format!("${}\r\n", payload.len());
        let mut writer = client.try_clone().unwrap();
        // Drain replies while sending so a pipeline cannot fill both sockets.
        thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..2 {
                    writer.write_all(b"*2\r\n$4\r\nECHO\r\n").unwrap();
                    writer.write_all(header.as_bytes()).unwrap();
                    writer.write_all(&payload).unwrap();
                    writer.write_all(b"\r\n").unwrap();
                }
                writer.shutdown(Shutdown::Write).unwrap();
            });
            for _ in 0..2 {
                read_reply(&mut client, header.as_bytes());
                read_reply(&mut client, &payload);
                read_reply(&mut client, b"\r\n");
            }
            assert_eof(&mut client);
        });
    });
}

#[test]
fn recovers_after_unknown_commands_and_wrong_arity() {
    with_server(|[mut client]| {
        exchange(
            &mut client,
            b"*1\r\n$3\r\nBAD\r\n",
            b"-ERR unknown command\r\n",
        );
        exchange(&mut client, PING, PONG);
        exchange(
            &mut client,
            b"*1\r\n$4\r\nECHO\r\n",
            b"-ERR wrong number of arguments for 'echo' command\r\n",
        );
        exchange(&mut client, ECHO, HELLO);
    });
}

#[test]
fn single_byte_writes_preserve_unicode_and_split_crlf() {
    with_server(|[mut client]| {
        for byte in "*2\r\n$4\r\nECHO\r\n$6\r\né🦀\r\n".as_bytes() {
            client.write_all(std::slice::from_ref(byte)).unwrap();
        }
        read_reply(&mut client, "$6\r\né🦀\r\n".as_bytes());
    });
}

#[test]
fn pipelined_shape_errors_keep_their_place_between_valid_replies() {
    with_server(|[mut client]| {
        let pipeline = [
            PING,
            b"+PING\r\n",
            b"*2\r\n$4\r\nECHO\r\n:1\r\n",
            ECHO,
            PING,
        ]
        .concat();
        client.write_all(&pipeline).unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        read_reply(&mut client, b"+PONG\r\n-ERR expected a command array\r\n-ERR arguments must be bulk strings\r\n$5\r\nhello\r\n+PONG\r\n");
        assert_eof(&mut client);
    });
}

#[test]
fn fragmented_pipeline_answers_before_the_next_request_is_complete() {
    with_server(|[mut client]| {
        // Withhold the suffix until PONG arrives. Waiting for the entire
        // pipeline before replying would hit the read deadline.
        exchange(&mut client, &[PING, b"*2\r"].concat(), PONG);
        client.write_all(b"\n$4\r\nECHO\r\n$5\r\nhe").unwrap();
        exchange(
            &mut client,
            &[b"llo\r\n".as_slice(), PING].concat(),
            b"$5\r\nhello\r\n+PONG\r\n",
        );
    });
}

#[test]
fn closes_on_eof_and_serves_the_next_client() {
    with_server(|[mut first, mut second]| {
        exchange(&mut first, ECHO, HELLO);
        first.shutdown(Shutdown::Write).unwrap();
        assert_eof(&mut first);
        exchange(&mut second, PING, PONG);
    });
}

#[test]
fn half_close_reports_truncation_after_completed_replies() {
    for partial in [
        b"*1\r".as_slice(),
        b"*2\r\n$4\r\nECHO\r\n$5\r\nhel",
        b"*1\r\n*1\r\n",
    ] {
        with_server(|[mut first, mut second]| {
            first.write_all(&[PING, partial].concat()).unwrap();
            first.shutdown(Shutdown::Write).unwrap();
            read_reply(&mut first, b"+PONG\r\n-ERR truncated request\r\n");
            assert_eof(&mut first);
            exchange(&mut second, PING, PONG);
        });
    }
}

#[test]
fn protocol_errors_close_only_the_bad_connection_without_resynchronizing() {
    for invalid in [b"?".as_slice(), b"$1\r\nx\r!", b"*-2\r\n", b"$16777217\r\n"] {
        with_server(|[mut first, mut second]| {
            let pipeline = [PING, invalid, PING].concat();
            exchange(&mut first, &pipeline, b"+PONG\r\n-ERR protocol error\r\n");
            assert_eof(&mut first);
            exchange(&mut second, PING, PONG);
        });
    }
}

#[test]
fn continues_after_a_client_write_failure() {
    let listener = server::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut first = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    set_timeouts(&first);
    listener.set_nonblocking(true).unwrap();
    let (broken, _) = listener.accept().unwrap();
    set_timeouts(&broken);
    // Force the PONG write to fail without racing a remote reset.
    broken.shutdown(Shutdown::Write).unwrap();
    first.write_all(PING).unwrap();
    first.shutdown(Shutdown::Write).unwrap();

    let mut second = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    set_timeouts(&second);
    thread::scope(|scope| {
        scope.spawn(|| {
            let next = listener
                .incoming()
                .take(1)
                .map(|stream| stream.inspect(set_timeouts));
            server::serve(std::iter::once(Ok(broken)).chain(next)).unwrap();
        });
        exchange(&mut second, PING, PONG);
        drop(second);
    });
}

#[test]
fn reports_an_occupied_address() {
    let listener = server::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let error = server::bind(&address).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AddrInUse);
    assert!(error.to_string().contains(&address));
}

#[test]
fn skips_transient_accept_errors_but_returns_a_listener_failure() {
    let incoming = [
        ErrorKind::Interrupted,
        ErrorKind::ConnectionAborted,
        ErrorKind::ConnectionReset,
        ErrorKind::PermissionDenied,
    ]
    .into_iter()
    .map(|kind| Err(io::Error::from(kind)));
    assert_eq!(
        server::serve(incoming).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
}
