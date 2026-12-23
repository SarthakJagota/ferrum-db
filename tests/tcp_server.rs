use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

use ferrumdb::protocol::{Frame, encode};
use ferrumdb::server;

const ENGINES: [server::Engine; 2] = [
    server::Engine::Mutex,
    server::Engine::Dedicated { queue_capacity: 1 },
];

const TIMEOUT: Duration = Duration::from_secs(5);

fn set_timeouts(stream: &TcpStream) {
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(TIMEOUT)).unwrap();
}

fn with_server<const N: usize>(exercise: impl Fn([TcpStream; N])) {
    for engine in ENGINES {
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
                server::serve_with_engine(incoming, engine).unwrap();
            });
            exercise(clients);
        });
    }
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
    after_failed_response(PING, |second| {
        first_completion(second);
        exchange(second, PING, PONG);
    });
}

#[test]
fn completed_set_survives_a_failed_response_write() {
    after_failed_response(&request(&[b"SET", b"k", b"v"]), |second| {
        first_completion(second);
        exchange(second, &request(&[b"GET", b"k"]), b"$1\r\nv\r\n");
    });
}

// The disabled write half prevents an acknowledgement. Accept order no
// longer orders commands, so wait for the first client's completed request.
// Each INFO excludes itself but includes every earlier probe.
fn first_completion(second: &mut TcpStream) -> (String, u64) {
    let deadline = Instant::now() + TIMEOUT;
    let mut probes = 0;
    loop {
        assert!(Instant::now() < deadline, "first worker did not execute");
        second.write_all(&request(&[b"INFO", b"STATS"])).unwrap();
        let stats = read_info(second);
        let processed = metric(&stats, "total_commands_processed");
        if processed != probes {
            assert_eq!(processed, probes + 1);
            return (stats, probes);
        }
        probes += 1;
    }
}

fn after_failed_response(first_request: &[u8], verify: impl Fn(&mut TcpStream)) {
    for engine in ENGINES {
        let listener = server::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let mut first = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
        set_timeouts(&first);
        listener.set_nonblocking(true).unwrap();
        let (broken, _) = listener.accept().unwrap();
        set_timeouts(&broken);
        // Force the reply write to fail without racing a remote reset.
        broken.shutdown(Shutdown::Write).unwrap();
        first.write_all(first_request).unwrap();
        first.shutdown(Shutdown::Write).unwrap();

        let mut second = TcpStream::connect_timeout(&address, TIMEOUT).unwrap();
        set_timeouts(&second);
        thread::scope(|scope| {
            scope.spawn(|| {
                let next = listener
                    .incoming()
                    .take(1)
                    .map(|stream| stream.inspect(set_timeouts));
                server::serve_with_engine(std::iter::once(Ok(broken)).chain(next), engine).unwrap();
            });
            verify(&mut second);
            drop(second);
        });
    }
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
    for engine in ENGINES {
        let incoming = [
            ErrorKind::Interrupted,
            ErrorKind::ConnectionAborted,
            ErrorKind::ConnectionReset,
            ErrorKind::PermissionDenied,
        ]
        .into_iter()
        .map(|kind| Err(io::Error::from(kind)));
        assert_eq!(
            server::serve_with_engine(incoming, engine)
                .unwrap_err()
                .kind(),
            ErrorKind::PermissionDenied
        );
    }
}

fn request(parts: &[&[u8]]) -> Vec<u8> {
    let frame = Frame::Array(
        parts
            .iter()
            .map(|p| Frame::BulkString(p.to_vec()))
            .collect(),
    );
    let mut wire = Vec::new();
    encode(&frame, &mut wire).unwrap();
    wire
}

#[test]
fn keys_are_binary_case_sensitive_and_may_be_empty() {
    with_server(|[mut client]| {
        for (key, value) in [
            (b"".as_slice(), b"".as_slice()),
            (b"k", b"lower"),
            (b"K", b"upper"),
            (b"\xff\0\r\n", b"\x80\r\n\0\xff"),
        ] {
            exchange(&mut client, &request(&[b"SeT", key, value]), b"+OK\r\n");
        }
        exchange(&mut client, &request(&[b"get", b""]), b"$0\r\n\r\n");
        exchange(&mut client, &request(&[b"GET", b"k"]), b"$5\r\nlower\r\n");
        exchange(&mut client, &request(&[b"GET", b"K"]), b"$5\r\nupper\r\n");
        exchange(
            &mut client,
            &request(&[b"GET", b"\xff\0\r\n"]),
            b"$5\r\n\x80\r\n\0\xff\r\n",
        );
        exchange(
            &mut client,
            &request(&[b"exists", b"", b"\xff\0\r\n", b""]),
            b":3\r\n",
        );
        exchange(
            &mut client,
            &request(&[b"del", b"", b"\xff\0\r\n"]),
            b":2\r\n",
        );
        exchange(&mut client, &request(&[b"GET", b""]), b"$-1\r\n");
    });
}

#[test]
fn three_clients_share_one_database_and_other_servers_start_empty() {
    let get = request(&[b"GET", b"k"]);
    with_server(|[mut a, mut b, mut c]| {
        exchange(&mut a, &request(&[b"SET", b"k", b"first"]), b"+OK\r\n");
        drop(a);
        exchange(&mut b, &get, b"$5\r\nfirst\r\n");
        exchange(&mut b, &request(&[b"SET", b"k", b"second"]), b"+OK\r\n");
        drop(b);
        // Run a separate server while the first one still owns its database.
        with_server(|[mut other]| {
            exchange(&mut other, &get, b"$-1\r\n");
            exchange(
                &mut other,
                &request(&[b"SET", b"k", b"isolated"]),
                b"+OK\r\n",
            );
        });
        exchange(&mut c, &get, b"$6\r\nsecond\r\n");
    });
    with_server(|[mut restarted]| exchange(&mut restarted, &get, b"$-1\r\n"));
}

#[test]
fn one_write_executes_mutations_errors_and_duplicate_keys_in_order() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"SET", b"a", b"old"]),
            request(&[b"GET", b"a"]),
            request(&[b"SET", b"a", b"new"]),
            request(&[b"SET", b"b", b"two"]),
            request(&[b"SET", b"a", b"bad", b"GET"]),
            request(&[b"GET", b"a"]),
            request(&[b"EXISTS", b"a", b"a", b"b", b"missing"]),
            request(&[b"DEL", b"a", b"a", b"missing", b"b"]),
            request(&[b"EXISTS", b"a", b"b"]),
            request(&[b"GET", b"a"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b"+OK\r\n$3\r\nold\r\n+OK\r\n+OK\r\n\
            -ERR syntax error\r\n$3\r\nnew\r\n\
            :3\r\n:2\r\n:0\r\n$-1\r\n",
        );
        exchange(&mut client, PING, PONG);
    });
}

#[test]
fn invalid_last_del_argument_leaves_every_key_intact() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"SET", b"a", b"1"]),
            request(&[b"SET", b"b", b"2"]),
            b"*4\r\n$3\r\nDEL\r\n$1\r\na\r\n$1\r\nb\r\n:3\r\n".to_vec(),
            request(&[b"GET", b"a"]),
            request(&[b"GET", b"b"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b"+OK\r\n+OK\r\n-ERR arguments must be bulk strings\r\n$1\r\n1\r\n$1\r\n2\r\n",
        );
    });
}

#[test]
fn fragmented_set_and_incomplete_next_set_preserve_order() {
    with_server(|[mut client]| {
        let key = "水".as_bytes();
        let value = "é🦀".as_bytes();
        for byte in request(&[b"SET", key, value]) {
            client.write_all(&[byte]).unwrap();
        }
        read_reply(&mut client, b"+OK\r\n");
        // The GET must finish while the next SET still lacks its bulk header LF.
        let mut prefix = request(&[b"GET", key]);
        prefix.extend_from_slice("*3\r\n$3\r\nSET\r\n$3\r\n水\r\n$4\r".as_bytes());
        exchange(&mut client, &prefix, "$6\r\né🦀\r\n".as_bytes());
        client.write_all(b"\n\0\r\n\xff\r").unwrap();
        let mut tail = vec![b'\n'];
        tail.extend(request(&[b"GET", key]));
        exchange(&mut client, &tail, b"+OK\r\n$4\r\n\0\r\n\xff\r\n");
    });
}

#[test]
fn partial_and_malformed_sets_cannot_replace_completed_data() {
    with_server(|[mut first, mut second, mut third]| {
        let get = request(&[b"GET", b"k"]);
        let mut pipeline = request(&[b"SET", b"k", b"safe"]);
        // Even all four data bytes and a CR do not complete this SET.
        pipeline.extend_from_slice(b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$4\r\nlost\r");
        first.write_all(&pipeline).unwrap();
        first.shutdown(Shutdown::Write).unwrap();
        read_reply(&mut first, b"+OK\r\n-ERR truncated request\r\n");
        assert_eof(&mut first);
        exchange(&mut second, &get, b"$4\r\nsafe\r\n");
        let mut malformed = b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$3\r\nbad\r!".to_vec();
        malformed.extend(request(&[b"DEL", b"k"]));
        exchange(&mut second, &malformed, b"-ERR protocol error\r\n");
        assert_eof(&mut second);
        exchange(&mut third, &get, b"$4\r\nsafe\r\n");
        exchange(&mut third, PING, PONG);
    });
}

#[test]
fn dropped_client_with_incomplete_set_leaves_the_previous_value() {
    with_server(|[mut first, mut second]| {
        exchange(&mut first, &request(&[b"SET", b"k", b"old"]), b"+OK\r\n");
        first
            .write_all(b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$5\r\nab")
            .unwrap();
        drop(first);
        exchange(&mut second, &request(&[b"GET", b"k"]), b"$3\r\nold\r\n");
    });
}

#[test]
fn round_trips_a_mebibyte_without_duplex_backpressure() {
    with_server(|[mut client]| {
        let payload: Vec<u8> = (0..=255).cycle().take(1024 * 1024).collect();
        // Finish the upload and read OK before asking for the large download.
        exchange(
            &mut client,
            &request(&[b"SET", b"large", &payload]),
            b"+OK\r\n",
        );
        client.write_all(&request(&[b"GET", b"large"])).unwrap();
        read_reply(&mut client, b"$1048576\r\n");
        read_reply(&mut client, &payload);
        read_reply(&mut client, b"\r\n");
        exchange(&mut client, PING, PONG);
    });
}

#[test]
fn ordered_batch_pipeline_exposes_writes_and_conditional_rejections() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"MSET", b"a", b"1", b"b", b"2"]),
            request(&[b"MGET", b"a", b"b", b"missing"]),
            request(&[b"SET", b"a", b"10", b"NX"]),
            request(&[b"SET", b"b", b"20", b"XX"]),
            request(&[b"MGET", b"a", b"b", b"a"]),
            request(&[b"DEL", b"a"]),
            request(&[b"EXISTS", b"a", b"b"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b"+OK\r\n*3\r\n$1\r\n1\r\n$1\r\n2\r\n$-1\r\n$-1\r\n+OK\r\n\
              *3\r\n$1\r\n1\r\n$2\r\n20\r\n$1\r\n1\r\n:1\r\n:1\r\n",
        );
    });
}

#[test]
fn conditional_writes_observe_prior_clients_and_leave_missing_keys_absent() {
    with_server(|[mut first, mut second, mut third]| {
        exchange(
            &mut first,
            &request(&[b"set", b"k", b"one", b"Nx"]),
            b"+OK\r\n",
        );
        drop(first);
        let pipeline = [
            request(&[b"SET", b"k", b"bad", b"nx"]),
            request(&[b"SET", b"missing", b"bad", b"xX"]),
            request(&[b"MGET", b"k", b"missing"]),
            request(&[b"SeT", b"k", b"two", b"xx"]),
        ]
        .concat();
        exchange(
            &mut second,
            &pipeline,
            b"$-1\r\n$-1\r\n*2\r\n$3\r\none\r\n$-1\r\n+OK\r\n",
        );
        drop(second);
        exchange(
            &mut third,
            &request(&[b"MGET", b"missing", b"k"]),
            b"*2\r\n$-1\r\n$3\r\ntwo\r\n",
        );
    });
}

#[test]
fn fragmented_batches_preserve_binary_empty_and_duplicate_positions() {
    with_server(|[mut client]| {
        let binary = b"\0\xff\r\n";
        let data = b"\x80\0\r\n";
        let payload: Vec<u8> = (0..=255).cycle().take(8192).collect();
        let set = request(&[
            b"mSeT", binary, b"old", b"", b"", binary, data, b"large", &payload,
        ]);
        for chunk in set.chunks(127) {
            client.write_all(chunk).unwrap();
        }
        read_reply(&mut client, b"+OK\r\n");
        exchange(
            &mut client,
            &request(&[b"GET", binary]),
            b"$4\r\n\x80\0\r\n\r\n",
        );
        let get = request(&[b"mget", b"", binary, b"none", binary, b"large"]);
        for byte in get {
            client.write_all(&[byte]).unwrap();
        }
        read_reply(
            &mut client,
            b"*5\r\n$0\r\n\r\n$4\r\n\x80\0\r\n\r\n$-1\r\n$4\r\n\x80\0\r\n\r\n$8192\r\n",
        );
        read_reply(&mut client, &payload);
        read_reply(&mut client, b"\r\n");
    });
}

#[test]
fn invalid_batches_and_options_do_not_consume_following_requests() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"SET", b"a", b"old"]),
            request(&[b"MSET", b"a", b"bad", b"b"]),
            b"*5\r\n$4\r\nMSET\r\n$1\r\na\r\n$1\r\n1\r\n$1\r\nb\r\n:2\r\n".to_vec(),
            request(&[b"SET", b"a", b"bad", b"NX", b"XX"]),
            request(&[b"MGET", b"a", b"b"]),
            request(&[b"MSET", b"a", b"new", b"b", b"ok"]),
            request(&[b"GET", b"a"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b"+OK\r\n-ERR wrong number of arguments for 'mset' command\r\n\
            -ERR arguments must be bulk strings\r\n-ERR syntax error\r\n\
            *2\r\n$3\r\nold\r\n$-1\r\n+OK\r\n$3\r\nnew\r\n",
        );
    });
}

#[test]
fn oversized_mget_returns_only_an_error_then_the_pipeline_continues() {
    with_server(|[mut client]| {
        let data = vec![0xff; 65_536];
        exchange(&mut client, &request(&[b"SET", b"blob", &data]), b"+OK\r\n");
        let mut args = vec![b"MGET".as_slice()];
        args.extend(std::iter::repeat_n(b"blob".as_slice(), 512));
        let oversized = request(&args);
        assert!(oversized.len() > 4096);
        let pipeline = [
            request(&[b"MGET", b"x"]),
            oversized,
            request(&[b"MGET", b"blob"]),
            request(&[b"SET", b"blob", b"v", b"XX"]),
            request(&[b"MGET", b"blob", b"x"]),
        ]
        .concat();
        client.write_all(&pipeline).unwrap();
        read_reply(
            &mut client,
            b"*1\r\n$-1\r\n-ERR response exceeds configured limit\r\n*1\r\n$65536\r\n",
        );
        read_reply(&mut client, &data);
        read_reply(&mut client, b"\r\n+OK\r\n*2\r\n$1\r\nv\r\n$-1\r\n");
        exchange(&mut client, PING, PONG);
    });
}

#[test]
fn integer_pipeline_replies_in_order_with_decimal_get_and_mget() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"SET", b"counter", b"10"]),
            request(&[b"INCR", b"counter"]),
            request(&[b"INCRBY", b"counter", b"20"]),
            request(&[b"DECR", b"counter"]),
            request(&[b"DECRBY", b"counter", b"5"]),
            request(&[b"GET", b"counter"]),
            request(&[b"MGET", b"counter", b"missing"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b"+OK\r\n:11\r\n:31\r\n:30\r\n:25\r\n$2\r\n25\r\n*2\r\n$2\r\n25\r\n$-1\r\n",
        );
    });
}

#[test]
fn integer_overflow_preserves_the_value_and_next_pipeline_reply() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"SET", b"counter", b"9223372036854775807"]),
            request(&[b"INCR", b"counter"]),
            request(&[b"GET", b"counter"]),
            request(&[b"DECR", b"counter"]),
            request(&[b"GET", b"counter"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b"+OK\r\n-ERR increment or decrement would overflow\r\n\
              $19\r\n9223372036854775807\r\n:9223372036854775806\r\n$19\r\n9223372036854775806\r\n",
        );
        exchange(&mut client, PING, PONG);
    });
}

#[test]
fn integer_command_errors_consume_only_their_own_request() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"DECR", b"k"]),
            request(&[b"DECRBY", b"k", b"-9223372036854775808"]),
            request(&[b"INCRBY", b"k", b"01"]),
            b"*3\r\n$6\r\nINCRBY\r\n$1\r\nk\r\n:1\r\n".to_vec(),
            request(&[b"DECRBY", b"k"]),
            request(&[b"DECRBY", b"k", b"-8"]),
            request(&[b"SET", b"x", b"\xff"]),
            request(&[b"INCR", b"x"]),
            request(&[b"MGET", b"k", b"x"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b":-1\r\n-ERR decrement would overflow\r\n\
              -ERR value is not an integer or out of range\r\n\
              -ERR arguments must be bulk strings\r\n\
              -ERR wrong number of arguments for 'decrby' command\r\n:7\r\n+OK\r\n\
              -ERR value is not an integer or out of range\r\n*2\r\n$1\r\n7\r\n$1\r\n\xff\r\n",
        );
        exchange(
            &mut client,
            &request(&[b"INCRBY", b"missing", &vec![b'9'; 65_536]]),
            b"-ERR value is not an integer or out of range\r\n",
        );
        exchange(&mut client, &request(&[b"EXISTS", b"missing"]), b":0\r\n");
        exchange(&mut client, &request(&[b"INCR", b"k"]), b":8\r\n");
    });
}

#[test]
fn fragmented_integer_commands_share_binary_counters_across_connections() {
    with_server(|[mut first, mut second]| {
        let key = b"\0\xff\r\n";
        // Split command names, the sign, digits and each CRLF between writes.
        for byte in request(&[b"iNcRbY", key, b"-123"]) {
            first.write_all(&[byte]).unwrap();
        }
        read_reply(&mut first, b":-123\r\n");
        exchange(
            &mut first,
            &request(&[b"SET", key, b"1", b"NX"]),
            b"$-1\r\n",
        );
        exchange(
            &mut first,
            &request(&[b"DECRBY", key, b"-23"]),
            b":-100\r\n",
        );
        drop(first);
        exchange(&mut second, &request(&[b"GET", key]), b"$4\r\n-100\r\n");
        exchange(
            &mut second,
            &request(&[b"SET", key, b"9", b"XX"]),
            b"+OK\r\n",
        );
        exchange(&mut second, &request(&[b"INCR", key]), b":10\r\n");
        exchange(&mut second, &request(&[b"DECR", key]), b":9\r\n");
    });
}

#[test]
fn append_strlen_and_dbsize_pipeline_keeps_exact_reply_order() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"DBSIZE"]),
            request(&[b"SET", b"name", b"Sarthak"]),
            request(&[b"APPEND", b"name", b" Jagota"]),
            request(&[b"STRLEN", b"name"]),
            request(&[b"GET", b"name"]),
            request(&[b"APPEND", b"language", b"Rust"]),
            request(&[b"DBSIZE"]),
            request(&[b"DEL", b"name"]),
            request(&[b"DBSIZE"]),
            request(&[b"STRLEN", b"name"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b":0\r\n+OK\r\n:14\r\n:14\r\n$14\r\nSarthak Jagota\r\n:4\r\n:2\r\n:1\r\n:1\r\n:0\r\n",
        );
    });
}

#[test]
fn fragmented_binary_appends_and_empty_values_survive_reconnect() {
    with_server(|[mut first, mut second]| {
        let key = b"\0\xff\r\n";
        let pipeline = [
            request(&[b"aPpEnD", key, b"\xff\0\r\n"]),
            request(&[b"APPEND", key, b"0123456789"]),
            request(&[b"APPEND", b"", b""]),
            request(&[b"sTrLeN", key]),
            request(&[b"dbsize"]),
        ]
        .concat();
        // Every header (including a two-digit bulk length) and CRLF spans writes.
        for byte in pipeline {
            first.write_all(&[byte]).unwrap();
        }
        read_reply(&mut first, b":4\r\n:14\r\n:0\r\n:14\r\n:2\r\n");
        drop(first);

        exchange(&mut second, &request(&[b"DBSIZE"]), b":2\r\n");
        exchange(
            &mut second,
            &request(&[b"MGET", key, b"", b"missing"]),
            b"*3\r\n$14\r\n\xff\0\r\n0123456789\r\n$0\r\n\r\n$-1\r\n",
        );
        let payload = vec![0x80; 16_384];
        exchange(
            &mut second,
            &request(&[b"APPEND", key, &payload]),
            b":16398\r\n",
        );
        exchange(
            &mut second,
            &request(&[b"GET", key]),
            b"$16398\r\n\xff\0\r\n0123456789",
        );
        read_reply(&mut second, &payload);
        read_reply(&mut second, b"\r\n");
    });
}

#[test]
fn append_pipeline_recovers_from_arity_type_and_arithmetic_errors() {
    with_server(|[mut client]| {
        let pipeline = [
            request(&[b"APPEND", b"k", b"10"]),
            request(&[b"SET", b"k", b"ignored", b"NX"]),
            request(&[b"APPEND", b"k"]),
            request(&[b"STRLEN", b"k", b"x"]),
            request(&[b"DBSIZE", b"k"]),
            b"*3\r\n$6\r\nAPPEND\r\n$1\r\nk\r\n:3\r\n".to_vec(),
            request(&[b"APPEND", b"k", b"5"]),
            request(&[b"INCR", b"k"]),
            request(&[b"SET", b"k", b"100", b"XX"]),
            request(&[b"APPEND", b"k", b"abc"]),
            request(&[b"INCR", b"k"]),
            request(&[b"GET", b"k"]),
            request(&[b"STRLEN", b"k"]),
            request(&[b"DBSIZE"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b":2\r\n$-1\r\n-ERR wrong number of arguments for 'append' command\r\n\
              -ERR wrong number of arguments for 'strlen' command\r\n\
              -ERR wrong number of arguments for 'dbsize' command\r\n\
              -ERR arguments must be bulk strings\r\n:3\r\n:106\r\n+OK\r\n:6\r\n\
              -ERR value is not an integer or out of range\r\n$6\r\n100abc\r\n:6\r\n:1\r\n",
        );
        exchange(&mut client, PING, PONG);
    });
}

#[test]
fn append_at_sixteen_mib_checks_every_byte_and_recovers_in_pipeline() {
    with_server(|[mut client]| {
        // Stream the fixture both ways so the test client only buffers a chunk.
        const PREFIX: usize = 16 * 1024 * 1024 - 1;
        let chunk: Vec<u8> = (0..=255).cycle().take(16_384).collect();
        client
            .write_all(b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$16777215\r\n")
            .unwrap();
        for offset in (0..PREFIX).step_by(chunk.len()) {
            client
                .write_all(&chunk[..chunk.len().min(PREFIX - offset)])
                .unwrap();
        }
        client.write_all(b"\r\n").unwrap();
        read_reply(&mut client, b"+OK\r\n");
        let pipeline = [
            request(&[b"STRLEN", b"k"]),
            request(&[b"APPEND", b"k", b"!"]),
            request(&[b"STRLEN", b"k"]),
            request(&[b"APPEND", b"k", b""]),
            request(&[b"APPEND", b"k", b"x"]),
            request(&[b"STRLEN", b"k"]),
            request(&[b"GET", b"k"]),
        ]
        .concat();
        exchange(
            &mut client,
            &pipeline,
            b":16777215\r\n:16777216\r\n:16777216\r\n:16777216\r\n\
              -ERR string exceeds configured limit\r\n:16777216\r\n$16777216\r\n",
        );
        for offset in (0..PREFIX).step_by(chunk.len()) {
            read_reply(&mut client, &chunk[..chunk.len().min(PREFIX - offset)]);
        }
        read_reply(&mut client, b"!\r\n");
        exchange(&mut client, PING, PONG);
        exchange(&mut client, &request(&[b"DEL", b"k"]), b":1\r\n");
        exchange(&mut client, &request(&[b"DBSIZE"]), b":0\r\n");
    });
}

#[test]
fn oversized_incoming_bulk_closes_only_that_connection_before_append() {
    with_server(|[mut first, mut second]| {
        exchange(&mut first, &request(&[b"APPEND", b"k", b"old"]), b":3\r\n");
        // The invalid declaration alone exceeds the decoder's incoming bulk limit.
        exchange(
            &mut first,
            b"*3\r\n$6\r\nAPPEND\r\n$1\r\nk\r\n$16777217\r\n",
            b"-ERR protocol error\r\n",
        );
        assert_eof(&mut first);
        exchange(&mut second, &request(&[b"GET", b"k"]), b"$3\r\nold\r\n");
        exchange(&mut second, &request(&[b"APPEND", b"k", b"!"]), b":4\r\n");
    });
}

// Read just one bulk reply, leaving the next pipelined response untouched.
fn read_info(client: &mut TcpStream) -> String {
    read_reply(client, b"$");
    let mut digits = Vec::new();
    loop {
        let mut byte = [0];
        client.read_exact(&mut byte).unwrap();
        if byte[0] == b'\r' {
            break;
        }
        assert!(byte[0].is_ascii_digit() && digits.len() < 5);
        digits.push(byte[0]);
    }
    read_reply(client, b"\n");
    let len = std::str::from_utf8(&digits)
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(len <= 4096);
    let mut body = vec![0; len];
    client.read_exact(&mut body).unwrap();
    read_reply(client, b"\r\n");
    let text = String::from_utf8(body).unwrap();
    assert!(!text.replace("\r\n", "").contains(['\r', '\n']));
    text
}

fn metric(text: &str, name: &str) -> u64 {
    let (_, value) = text
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| *key == name)
        .unwrap_or_else(|| panic!("missing {name} in {text}"));
    value.parse().unwrap()
}

#[test]
fn info_server_reports_the_actual_port_and_monotonic_uptime() {
    with_server(|[mut first, mut second]| {
        let address = first.peer_addr().unwrap();
        for byte in request(&[b"iNFO", b"seRvER"]) {
            first.write_all(&[byte]).unwrap();
        }
        let server = read_info(&mut first);
        assert!(server.starts_with("# Server\r\n"));
        assert!(server.contains(&format!(
            "ferrumdb_version:{}\r\n",
            env!("CARGO_PKG_VERSION")
        )));
        assert!(!server.contains("redis_version:"));
        assert_eq!(metric(&server, "tcp_port"), u64::from(address.port()));
        assert_eq!(metric(&server, "arch_bits"), u64::from(usize::BITS));
        assert!(server.contains(&format!("os:{}\r\n", std::env::consts::OS)));
        let uptime = metric(&server, "uptime_in_seconds");
        assert_eq!(metric(&server, "uptime_in_days"), uptime / 86_400);
        drop(first);
        second
            .write_all(&request(&[b"INFO", b"stats", b"server", b"Stats"]))
            .unwrap();
        let next = read_info(&mut second);
        assert!(metric(&next, "uptime_in_seconds") >= uptime);
        assert_eq!(metric(&next, "total_connections_received"), 2);
        assert_eq!(metric(&next, "total_commands_processed"), 1);
        assert_eq!(next.matches("# Stats\r\n").count(), 1);
        assert!(next.contains("\r\n\r\n# Stats\r\n"));
        assert!(!next.contains("# Memory"));
    });
}

#[test]
fn info_stats_snapshot_precedes_itself_and_counts_pipeline_outcomes_once() {
    with_server(|[mut client]| {
        let stats = request(&[b"INFO", b"stats"]);
        let pipeline = [
            stats.clone(),
            request(&[b"MSET", b"a", b"x", b"b", b"2", b"b", b"3"]),
            request(&[b"INCR", b"a"]),
            request(&[b"SET", b"b", b"4", b"NX"]),
            request(&[b"UNKNOWN"]),
            b"*2\r\n$4\r\nINFO\r\n:3\r\n".to_vec(),
            b":42\r\n".to_vec(),
            request(&[b"DEL", b"b", b"b"]),
            stats.clone(),
            stats,
        ]
        .concat();
        client.write_all(&pipeline).unwrap();
        let initial = read_info(&mut client);
        assert_eq!(metric(&initial, "total_connections_received"), 1);
        assert_eq!(metric(&initial, "total_commands_processed"), 0);
        read_reply(
            &mut client,
            b"+OK\r\n-ERR value is not an integer or out of range\r\n\
            $-1\r\n-ERR unknown command\r\n-ERR arguments must be bulk strings\r\n\
            -ERR expected a command array\r\n:1\r\n",
        );
        let snapshot = read_info(&mut client);
        for (name, value) in [
            ("total_commands_processed", 8),
            ("ferrumdb_commands_succeeded", 4),
            ("ferrumdb_command_errors", 4),
            ("ferrumdb_protocol_errors", 0),
            ("ferrumdb_successful_writes", 3),
            ("ferrumdb_successful_deletions", 1),
            ("ferrumdb_successful_mutations", 4),
            ("ferrumdb_failed_mutations", 1),
            ("ferrumdb_rejected_conditional_writes", 1),
        ] {
            assert_eq!(metric(&snapshot, name), value, "{name}");
        }
        let next = read_info(&mut client);
        assert_eq!(metric(&next, "total_commands_processed"), 9);
        assert_eq!(metric(&next, "ferrumdb_commands_succeeded"), 5);
        assert_eq!(metric(&next, "ferrumdb_command_errors"), 4);
        exchange(&mut client, PING, PONG);
    });
}

#[test]
fn info_protocol_errors_count_bad_and_truncated_frames_only_once() {
    with_server(|[mut http, mut malformed, mut partial, mut good]| {
        exchange(
            &mut http,
            b"GET / HTTP/1.1\r\n\r\n",
            b"-ERR protocol error\r\n",
        );
        assert_eof(&mut http);
        exchange(
            &mut malformed,
            &[PING, b"$-2\r\n", PING].concat(),
            b"+PONG\r\n-ERR protocol error\r\n",
        );
        assert_eof(&mut malformed);
        partial.write_all(b"*1\r\n$4\r\nINF").unwrap();
        partial.shutdown(Shutdown::Write).unwrap();
        read_reply(&mut partial, b"-ERR truncated request\r\n");
        assert_eof(&mut partial);

        good.write_all(&request(&[b"INFO"])).unwrap();
        let body = read_info(&mut good);
        assert_eq!(metric(&body, "total_connections_received"), 4);
        assert_eq!(metric(&body, "total_commands_processed"), 1);
        assert_eq!(metric(&body, "ferrumdb_commands_succeeded"), 1);
        assert_eq!(metric(&body, "ferrumdb_command_errors"), 0);
        assert_eq!(metric(&body, "ferrumdb_protocol_errors"), 3);
        assert_eq!(metric(&body, "ferrumdb_dataset_bytes"), 0);
        assert!(body.contains("# Keyspace\r\n\r\n# Persistence\r\n"));
        exchange(&mut good, PING, PONG);
    });
}

#[test]
fn info_bulk_boundaries_and_memory_follow_binary_mutations() {
    with_server(|[mut client]| {
        let key = b"\xff\0";
        exchange(
            &mut client,
            &request(&[b"INFO", b"keyspace"]),
            b"$12\r\n# Keyspace\r\n\r\n",
        );
        exchange(
            &mut client,
            &request(&[b"INFO", b"\xff\r\n"]),
            b"$0\r\n\r\n",
        );
        exchange(
            &mut client,
            &request(&[b"APPEND", key, b"a\0\r\n"]),
            b":4\r\n",
        );
        exchange(
            &mut client,
            &request(&[b"INFO", b"keyspace"]),
            b"$44\r\n# Keyspace\r\ndb0:keys=1,expires=0,avg_ttl=0\r\n\r\n",
        );
        for parts in [
            vec![b"INFO".as_slice()],
            vec![b"INFO", b"ALL"],
            vec![b"INFO", b"DEFAULT"],
            vec![b"INFO", b"EVERYTHING"],
        ] {
            client.write_all(&request(&parts)).unwrap();
            let all = read_info(&mut client);
            let headings: Vec<_> = all.lines().filter(|l| l.starts_with('#')).collect();
            assert_eq!(
                headings,
                [
                    "# Server",
                    "# Clients",
                    "# Memory",
                    "# Stats",
                    "# Keyspace",
                    "# Persistence"
                ]
            );
            assert_eq!(metric(&all, "ferrumdb_dataset_bytes"), 6);
            assert_eq!(metric(&all, "ferrumdb_successful_mutations"), 1);
            assert!(all.contains("db0:keys=1,expires=0,avg_ttl=0\r\n\r\n# Persistence\r\n"));
        }
        exchange(&mut client, &request(&[b"GET", key]), b"$4\r\na\0\r\n\r\n");
        exchange(&mut client, &request(&[b"DEL", key]), b":1\r\n");
        client.write_all(&request(&[b"INFO", b"memory"])).unwrap();
        let memory = read_info(&mut client);
        assert_eq!(metric(&memory, "ferrumdb_dataset_bytes"), 0);
        assert_eq!(metric(&memory, "ferrumdb_buffer_capacity_bytes"), 0);
        assert_eq!(metric(&memory, "ferrumdb_peak_dataset_bytes"), 6);
    });
}

#[test]
fn info_keeps_a_completed_command_even_after_a_failed_reply_write() {
    after_failed_response(&request(&[b"SET", b"k", b"v"]), |client| {
        let (stats, probes) = first_completion(client);
        assert_eq!(metric(&stats, "total_connections_received"), 2);
        assert_eq!(metric(&stats, "total_commands_processed"), probes + 1);
        assert_eq!(metric(&stats, "ferrumdb_commands_succeeded"), probes + 1);
        assert_eq!(metric(&stats, "ferrumdb_successful_writes"), 1);
        assert_eq!(metric(&stats, "ferrumdb_protocol_errors"), 0);
        assert_eq!(metric(&stats, "ferrumdb_command_errors"), 0);
    });
}

#[test]
fn lost_increment_reply_does_not_repeat_the_mutation() {
    after_failed_response(&request(&[b"INCR", b"counter"]), |second| {
        first_completion(second);
        exchange(second, &request(&[b"INCR", b"counter"]), b":2\r\n");
    });
}
