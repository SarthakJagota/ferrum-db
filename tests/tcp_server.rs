use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::Duration;

use ferrumdb::server;

const TIMEOUT: Duration = Duration::from_secs(5);

fn set_timeouts(stream: &TcpStream) {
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

fn assert_echo(client: &mut TcpStream, payload: &[u8]) {
    client.write_all(payload).unwrap();
    let mut received = vec![0; payload.len()];
    client.read_exact(&mut received).unwrap();
    assert_eq!(received, payload);
}

#[test]
fn connects_and_echoes_a_small_payload() {
    with_server(|[mut client]| assert_echo(&mut client, b"hello"));
}

#[test]
fn supports_multiple_exchanges_on_one_connection() {
    with_server(|[mut client]| {
        assert_echo(&mut client, b"first exchange");
        assert_echo(&mut client, b"x");
        assert_echo(&mut client, b"third exchange\r\n");
    });
}

#[test]
fn preserves_invalid_utf8_and_null_bytes() {
    with_server(|[mut client]| assert_echo(&mut client, b"\x00\xff\xfe\x80abc\x00"));
}

#[test]
fn echoes_a_large_payload_across_many_reads() {
    with_server(|[mut client]| {
        let payload: Vec<u8> = (0..=255).cycle().take(1024 * 1024 + 37).collect();
        let mut writer = client.try_clone().unwrap();
        // Drain echoes while sending so neither side fills both socket buffers.
        thread::scope(|scope| {
            scope.spawn(|| {
                writer.write_all(&payload).unwrap();
                writer.shutdown(Shutdown::Write).unwrap();
            });
            let mut received = Vec::new();
            client.read_to_end(&mut received).unwrap();
            assert_eq!(received.len(), payload.len());
            assert_eq!(received, payload);
        });
    });
}

#[test]
fn closes_on_eof_and_serves_the_next_client() {
    with_server(|[mut first, mut second]| {
        assert_echo(&mut first, b"first");
        first.shutdown(Shutdown::Write).unwrap();
        assert_eq!(first.read(&mut [0]).unwrap(), 0);
        assert_echo(&mut second, b"second");
    });
}

#[test]
fn continues_after_a_client_write_failure() {
    let listener = server::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut first = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
    set_timeouts(&first);
    let (broken, _) = listener.accept().unwrap();
    set_timeouts(&broken);
    // Force the echo write to fail without racing a remote reset.
    broken.shutdown(Shutdown::Write).unwrap();
    first.write_all(b"cannot echo").unwrap();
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
        assert_echo(&mut second, b"still serving");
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
