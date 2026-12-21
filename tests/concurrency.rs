//! Real loopback clients. All socket operations and coordination waits have deadlines.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ferrumdb::protocol::{Frame, IncrementalDecoder, encode};
use ferrumdb::server;

const ENGINES: [server::Engine; 2] = [
    server::Engine::Mutex,
    server::Engine::Dedicated { queue_capacity: 1 },
];

const TIMEOUT: Duration = Duration::from_secs(5);

fn request(parts: &[&[u8]]) -> Vec<u8> {
    let frame = Frame::Array(
        parts
            .iter()
            .map(|part| Frame::BulkString(part.to_vec()))
            .collect(),
    );
    let mut bytes = Vec::new();
    encode(&frame, &mut bytes).unwrap();
    bytes
}

struct Client(BufReader<TcpStream>);

impl Client {
    fn send(&mut self, bytes: &[u8]) {
        self.0.get_mut().write_all(bytes).unwrap();
    }

    fn read(&mut self) -> Frame {
        let mut decoder = IncrementalDecoder::new();
        loop {
            let buf = self.0.fill_buf().expect("response before socket deadline");
            assert!(!buf.is_empty(), "EOF before reply");
            let (used, frame) = decoder.feed(buf).unwrap();
            assert!(used > 0);
            self.0.consume(used);
            if let Some(frame) = frame {
                return frame;
            }
        }
    }

    fn call(&mut self, parts: &[&[u8]]) -> Frame {
        self.send(&request(parts));
        self.read()
    }

    fn ping(&mut self) {
        assert_eq!(self.call(&[b"PING"]), Frame::SimpleString("PONG".into()));
    }
}

fn pair(listener: &std::net::TcpListener) -> (Client, TcpStream) {
    let client = TcpStream::connect_timeout(&listener.local_addr().unwrap(), TIMEOUT).unwrap();
    let deadline = Instant::now() + TIMEOUT;
    let peer = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "accept timed out");
                thread::yield_now();
            }
            Err(error) => panic!("accept failed: {error}"),
        }
    };
    peer.set_nonblocking(false).unwrap();
    // Leave the server deadline longer than the client assertion deadline.
    for (stream, timeout) in [(&client, TIMEOUT), (&peer, TIMEOUT * 3)] {
        stream.set_read_timeout(Some(timeout)).unwrap();
        stream.set_write_timeout(Some(timeout)).unwrap();
        stream.set_nodelay(true).unwrap();
    }
    (Client(BufReader::new(client)), peer)
}

fn with_clients<const N: usize>(exercise: impl Fn([Client; N])) {
    for engine in ENGINES {
        let listener = server::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut peers = Vec::with_capacity(N);
        let clients = std::array::from_fn(|_| {
            let (client, peer) = pair(&listener);
            peers.push(peer);
            client
        });
        thread::scope(|scope| {
            scope.spawn(move || {
                server::serve_with_engine(peers.into_iter().map(Ok), engine).unwrap()
            });
            exercise(clients);
        });
    }
}

#[test]
fn idle_client_does_not_block_another_ping() {
    with_clients(|[mut idle, mut active]| {
        idle.ping(); // Establish that the first connection is already being served.
        active.ping();
        idle.ping(); // It remained open while the second client ran.
    });
}

fn bulk(bytes: &[u8]) -> Frame {
    Frame::BulkString(bytes.to_vec())
}

impl Client {
    fn set(&mut self, key: &[u8], value: &[u8]) {
        assert_eq!(
            self.call(&[b"SET", key, value]),
            Frame::SimpleString("OK".into())
        );
    }

    fn integer(&mut self, parts: &[&[u8]]) -> i64 {
        let Frame::Integer(n) = self.call(parts) else {
            panic!("expected integer reply")
        };
        n
    }

    fn info(&mut self) -> String {
        let Frame::BulkString(body) = self.call(&[b"INFO"]) else {
            panic!("expected INFO bulk")
        };
        String::from_utf8(body).unwrap()
    }
}

fn metric(info: &str, name: &str) -> u64 {
    let (_, value) = info
        .lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| *key == name)
        .unwrap_or_else(|| panic!("missing {name}"));
    value.parse().unwrap()
}

// Each caller owns a different connection. All must get a PONG before the
// coordinator releases the workload. A failed peer cannot strand a barrier.
fn race<T: Send>(clients: &mut [Client], work: impl Fn(usize, &mut Client) -> T + Sync) -> Vec<T> {
    thread::scope(|scope| {
        let (ready, arrivals) = mpsc::channel();
        let work = &work;
        let mut starts = Vec::new();
        let mut handles = Vec::new();
        for (id, client) in clients.iter_mut().enumerate() {
            let ready = ready.clone();
            let (start, wait) = mpsc::channel();
            starts.push(start);
            handles.push(scope.spawn(move || {
                client.ping();
                ready.send(()).unwrap();
                wait.recv_timeout(TIMEOUT).unwrap();
                work(id, client)
            }));
        }
        drop(ready);
        for _ in &starts {
            arrivals.recv_timeout(TIMEOUT).unwrap();
        }
        for start in starts {
            start.send(()).unwrap();
        }
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    })
}

#[test]
fn acknowledged_writes_are_shared_between_live_clients() {
    with_clients(|[mut a, mut b]| {
        a.set(b"name", b"sarthak");
        assert_eq!(b.call(&[b"GET", b"name"]), bulk(b"sarthak"));
        assert_eq!(
            b.call(&[b"SET", b"name", b"updated", b"XX"]),
            Frame::SimpleString("OK".into())
        );
        assert_eq!(a.call(&[b"GET", b"name"]), bulk(b"updated"));
    });
}

#[test]
fn increments_return_every_number_exactly_once() {
    with_clients(|mut clients: [Client; 10]| {
        clients[0].set(b"counter", b"0");
        let returns = race(&mut clients, |_, client| {
            (0..100)
                .map(|_| client.integer(&[b"INCR", b"counter"]))
                .collect::<Vec<_>>()
        });
        let mut results: Vec<_> = returns.into_iter().flatten().collect();
        results.sort_unstable();
        assert_eq!(results, (1..=1000).collect::<Vec<_>>());
        assert_eq!(clients[0].call(&[b"GET", b"counter"]), bulk(b"1000"));
        println!("INCR: 10 clients x 100, every result 1..=1000 exactly once, final 1000");
    });
}

#[test]
fn exactly_one_nx_winner_owns_the_value() {
    with_clients(|mut clients: [Client; 10]| {
        let replies = race(&mut clients, |id, client| {
            let value = format!("client-{id}");
            match client.call(&[b"SET", b"winner", value.as_bytes(), b"NX"]) {
                Frame::SimpleString(s) if s == "OK" => Some(value),
                Frame::NullBulkString => None,
                other => panic!("unexpected NX reply {other:?}"),
            }
        });
        let winners: Vec<_> = replies.into_iter().flatten().collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(
            clients[0].call(&[b"GET", b"winner"]),
            bulk(winners[0].as_bytes())
        );
        let info = clients[0].info();
        assert_eq!(metric(&info, "ferrumdb_rejected_conditional_writes"), 9);
        assert_eq!(metric(&info, "ferrumdb_successful_writes"), 1);
        println!("SET NX: {} won, 9 rejected, GET matched", winners[0]);
    });
}

#[test]
fn appends_preserve_every_fixed_width_token_once() {
    with_clients(|mut clients: [Client; 8]| {
        let lengths = race(&mut clients, |id, client| {
            (0..32)
                .map(|i| client.integer(&[b"APPEND", b"log", &[id as u8, i, 0, 255]]))
                .collect::<Vec<_>>()
        });
        let mut lengths: Vec<_> = lengths.into_iter().flatten().collect();
        lengths.sort_unstable();
        assert_eq!(lengths, (1..=256).map(|n| n * 4).collect::<Vec<_>>());
        let Frame::BulkString(bytes) = clients[0].call(&[b"GET", b"log"]) else {
            panic!("missing log")
        };
        assert_eq!(bytes.len(), 1024);
        let mut tokens: Vec<_> = bytes.chunks(4).collect();
        tokens.sort_unstable();
        let expected: Vec<_> = (0..8)
            .flat_map(|id| (0..32).map(move |i| [id, i, 0, 255]))
            .collect();
        assert_eq!(tokens, expected);
    });
}

#[test]
fn independent_binary_keys_do_not_cross_connections() {
    with_clients(|mut clients: [Client; 6]| {
        race(&mut clients, |id, client| {
            let key = [0, id as u8, 255];
            for round in 0..32 {
                let value = [id as u8, 0, 255, round, b'\r', b'\n'];
                client.set(&key, &value);
                assert_eq!(client.call(&[b"GET", &key]), bulk(&value));
            }
        });
        for id in 0..6 {
            assert_eq!(
                clients[0].call(&[b"GET", &[0, id, 255]]),
                bulk(&[id, 0, 255, 31, b'\r', b'\n'])
            );
        }
    });
}

#[test]
fn mget_never_observes_a_torn_mset_pair() {
    with_clients(|mut clients: [Client; 6]| {
        let ok = Frame::SimpleString("OK".into());
        assert_eq!(
            clients[0].call(&[b"MSET", b"a", b"start", b"b", b"start"]),
            ok
        );
        race(&mut clients, |id, client| {
            for n in 0..100 {
                if id < 2 {
                    let value = [id as u8, n];
                    assert_eq!(client.call(&[b"MSET", b"a", &value, b"b", &value]), ok);
                } else {
                    let Frame::Array(pair) = client.call(&[b"MGET", b"a", b"b"]) else {
                        panic!("missing pair")
                    };
                    assert_eq!(pair.len(), 2);
                    assert!(matches!(pair[0], Frame::BulkString(_)));
                    assert_eq!(pair[0], pair[1]);
                }
            }
        });
        assert_eq!(
            metric(&clients[0].info(), "ferrumdb_successful_writes"),
            402
        );
    });
}

#[test]
fn an_incomplete_frame_neither_blocks_nor_leaks_into_another_client() {
    with_clients(|[mut a, mut b]| {
        let mut prefix = request(&[b"PING"]);
        let set = request(&[b"SET", b"k", b"\0\xff\r\n"]);
        prefix.extend_from_slice(&set[..set.len() - 1]);
        a.send(&prefix);
        assert_eq!(a.read(), Frame::SimpleString("PONG".into()));
        assert_eq!(b.call(&[b"GET", b"k"]), Frame::NullBulkString);
        b.set(b"other", b"intact");
        a.send(b"\n");
        assert_eq!(a.read(), Frame::SimpleString("OK".into()));
        assert_eq!(
            b.call(&[b"MGET", b"k", b"other"]),
            Frame::Array(vec![bulk(b"\0\xff\r\n"), bulk(b"intact")])
        );
    });
}

#[test]
fn malformed_client_is_isolated_and_counted_once() {
    with_clients(|[mut bad, mut good]| {
        good.set(b"keep", b"yes");
        bad.send(&[b"?".as_slice(), &request(&[b"DEL", b"keep"])].concat());
        assert_eq!(bad.read(), Frame::Error("ERR protocol error".into()));
        assert!(bad.0.fill_buf().unwrap().is_empty());
        assert_eq!(good.call(&[b"GET", b"keep"]), bulk(b"yes"));
        let info = good.info();
        assert_eq!(metric(&info, "ferrumdb_protocol_errors"), 1);
        assert_eq!(metric(&info, "ferrumdb_command_errors"), 0);
        assert_eq!(metric(&info, "total_commands_processed"), 2);
        good.ping();
    });
}

#[test]
fn concurrent_pipelines_keep_per_client_reply_order() {
    with_clients(|mut clients: [Client; 6]| {
        race(&mut clients, |id, client| {
            let key = [id as u8];
            let mut pipeline = Vec::new();
            for n in 0..32 {
                pipeline.extend(request(&[b"ECHO", &[id as u8, n]]));
                pipeline.extend(request(&[b"INCR", &key]));
                pipeline.extend(request(&[b"GET"]));
                pipeline.extend(request(&[b"GET", &key]));
            }
            client.send(&pipeline);
            for n in 0..32 {
                assert_eq!(client.read(), bulk(&[id as u8, n]));
                assert_eq!(client.read(), Frame::Integer(i64::from(n) + 1));
                assert_eq!(
                    client.read(),
                    Frame::Error("ERR wrong number of arguments for 'get' command".into())
                );
                assert_eq!(client.read(), bulk((n + 1).to_string().as_bytes()));
            }
        });
    });
}

#[test]
fn dbsize_counts_distinct_concurrent_creations_and_deletions() {
    with_clients(|mut clients: [Client; 6]| {
        race(&mut clients, |id, client| {
            for i in 0..20 {
                client.set(&[id as u8, i], b"");
            }
        });
        assert_eq!(clients[0].integer(&[b"DBSIZE"]), 120);
        race(&mut clients, |id, client| {
            for i in 0..20 {
                let key = [id as u8, i];
                assert_eq!(client.integer(&[b"DEL", &key, &key]), 1);
            }
        });
        assert_eq!(clients[0].integer(&[b"DBSIZE"]), 0);
    });
}

#[test]
fn stats_deltas_include_setup_and_exclude_the_current_info() {
    with_clients(|mut clients: [Client; 6]| {
        for client in &mut clients {
            client.ping();
        }
        let before = clients[0].info();
        assert_eq!(metric(&before, "total_connections_received"), 6);
        race(&mut clients, |id, client| {
            let key = [id as u8];
            client.set(&key, b"0");
            assert_eq!(
                client.call(&[b"SET", &key, b"9", b"NX"]),
                Frame::NullBulkString
            );
            assert_eq!(client.integer(&[b"INCR", &key]), 1);
            assert!(matches!(
                client.call(&[b"INCRBY", &key, b"01"]),
                Frame::Error(_)
            ));
            client.set(&key, b"bad");
            assert!(matches!(client.call(&[b"INCR", &key]), Frame::Error(_)));
            assert_eq!(client.integer(&[b"DEL", &key]), 1);
            assert_eq!(client.call(&[b"GET", &key]), Frame::NullBulkString);
        });
        let after = clients[0].info();
        // One baseline INFO, then one gate PING and eight commands per client.
        for (field, expected) in [
            ("total_connections_received", 0),
            ("total_commands_processed", 1 + 6 * 9),
            ("ferrumdb_commands_succeeded", 1 + 6 * 7),
            ("ferrumdb_command_errors", 12),
            ("ferrumdb_protocol_errors", 0),
            ("ferrumdb_successful_writes", 18),
            ("ferrumdb_successful_deletions", 6),
            ("ferrumdb_successful_mutations", 24),
            ("ferrumdb_rejected_conditional_writes", 6),
            ("ferrumdb_failed_mutations", 6),
        ] {
            assert_eq!(
                metric(&after, field) - metric(&before, field),
                expected,
                "{field}"
            );
        }
    });
}

#[test]
fn repeated_connect_and_disconnect_preserves_the_same_store() {
    for engine in ENGINES {
        let listener = server::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let (send, incoming) = mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(move || {
                let input = std::iter::from_fn(|| incoming.recv_timeout(TIMEOUT).ok().map(Ok));
                server::serve_with_engine(input, engine).unwrap();
            });
            for n in 1..=64 {
                let (mut client, peer) = pair(&listener);
                send.send(peer).unwrap();
                assert_eq!(client.integer(&[b"INCR", b"connections"]), n);
                client
                    .0
                    .get_mut()
                    .shutdown(std::net::Shutdown::Write)
                    .unwrap();
                assert!(client.0.fill_buf().unwrap().is_empty());
            }
            let (mut last, peer) = pair(&listener);
            send.send(peer).unwrap();
            drop(send);
            assert_eq!(metric(&last.info(), "total_connections_received"), 65);
            last.ping();
        });
    }
}

fn check_accounting(info: &str, count: u64) {
    assert_eq!(metric(info, "ferrumdb_key_bytes"), count * 2);
    assert_eq!(metric(info, "ferrumdb_value_bytes"), count * 5);
    assert_eq!(metric(info, "ferrumdb_dataset_bytes"), count * 7);
    let keys = metric(info, "ferrumdb_key_capacity_bytes");
    let values = metric(info, "ferrumdb_value_capacity_bytes");
    assert!(keys >= count * 2 && values >= count * 5);
    assert_eq!(
        metric(info, "ferrumdb_buffer_capacity_bytes"),
        keys + values
    );
    if count == 0 {
        assert_eq!(keys + values, 0);
        assert!(!info.contains("db0:"));
    } else {
        assert!(info.contains(&format!("db0:keys={count},expires=0,avg_ttl=0\r\n")));
    }
}

#[test]
fn memory_and_keyspace_snapshots_agree_during_writes_and_deletes() {
    with_clients(|mut clients: [Client; 5]| {
        for deleting in [false, true] {
            race(&mut clients, |id, client| {
                for n in 0..24 {
                    if id == 4 {
                        let info = client.info();
                        let count = metric(&info, "ferrumdb_successful_writes")
                            - metric(&info, "ferrumdb_successful_deletions");
                        check_accounting(&info, count);
                        assert!(metric(&info, "ferrumdb_peak_dataset_bytes") >= count * 7);
                    } else if deleting {
                        assert_eq!(client.integer(&[b"DEL", &[id as u8, n]]), 1);
                    } else {
                        client.set(&[id as u8, n], b"value");
                    }
                }
            });
            let info = clients[0].info();
            check_accounting(&info, if deleting { 0 } else { 96 });
            assert_eq!(metric(&info, "ferrumdb_peak_dataset_bytes"), 96 * 7);
        }
    });
}

#[test]
fn delayed_reader_does_not_hold_the_lock_and_gets_the_original_reply() {
    with_clients(|[mut slow, mut fast]| {
        let value = vec![b'x'; 65_536];
        fast.set(b"k", &value);
        let mut parts = vec![b"MGET".as_slice()];
        parts.extend(std::iter::repeat_n(b"k".as_slice(), 256));
        slow.send(&request(&parts));
        // Observe the header of a 16 MiB payload, then stop draining it.
        // No assumptions about OS send buffer capacity or scheduling.
        let mut header = [0; 6];
        slow.0.read_exact(&mut header).unwrap();
        assert_eq!(&header, b"*256\r\n");
        fast.ping();
        fast.set(b"k", b"new");
        assert_eq!(fast.call(&[b"GET", b"k"]), bulk(b"new"));

        let mut chunk = vec![0; 65_536];
        for _ in 0..256 {
            let mut header = [0; 8];
            slow.0.read_exact(&mut header).unwrap();
            assert_eq!(&header, b"$65536\r\n");
            slow.0.read_exact(&mut chunk).unwrap();
            assert_eq!(chunk, value);
            let mut end = [0; 2];
            slow.0.read_exact(&mut end).unwrap();
            assert_eq!(&end, b"\r\n");
        }
        assert_eq!(slow.call(&[b"GET", b"k"]), bulk(b"new"));
    });
}

#[test]
fn racing_appends_cannot_both_claim_the_final_byte() {
    with_clients(|mut clients: [Client; 2]| {
        clients[0].send(b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$16777215\r\n");
        let chunk = vec![0; 65_536];
        for _ in 0..255 {
            clients[0].send(&chunk);
        }
        clients[0].send(&chunk[..65_535]);
        clients[0].send(b"\r\n");
        assert_eq!(clients[0].read(), Frame::SimpleString("OK".into()));
        let replies = race(&mut clients, |id, client| {
            client.call(&[b"APPEND", b"k", &[id as u8]])
        });
        assert!(replies.contains(&Frame::Integer(16_777_216)));
        assert!(replies.contains(&Frame::Error("ERR string exceeds configured limit".into())));
        assert_eq!(clients[0].integer(&[b"STRLEN", b"k"]), 16_777_216);
        let info = clients[0].info();
        assert_eq!(metric(&info, "ferrumdb_successful_writes"), 2);
        assert_eq!(metric(&info, "ferrumdb_command_errors"), 1);
        assert_eq!(metric(&info, "ferrumdb_failed_mutations"), 0);
    });
}
