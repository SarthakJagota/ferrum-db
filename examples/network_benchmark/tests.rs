use super::*;
use std::net::TcpListener;

fn config(args: &str) -> Config {
    Config::parse(args.split_whitespace().map(str::to_owned)).unwrap()
}

#[test]
fn nearest_rank_handles_empty_singleton_and_ties() {
    assert_eq!(percentile(&[], 95), None);
    assert_eq!(percentile(&[18], 99), Some(18));
    assert_eq!(percentile(&[3, 3, 3, 4, 5, 5], 50), Some(3));
    let v: Vec<_> = (1..=100).collect();
    assert_eq!(percentile(&v, 95), Some(95));
    assert_eq!(percentile(&v, 99), Some(99));
}

#[test]
fn csv_merges_samples_and_uses_global_wall_time_for_successes() {
    let c = config("--clients 2 --operations 3 --workload get");
    let row = |port, samples: Vec<u64>, ok, failed| ResultRow {
        port,
        stats: Stats {
            samples,
            ok,
            failed,
            ..Stats::default()
        },
        end: Instant::now(),
        reads: 3,
    };
    let mut rows = [row(1, vec![1, 2, 100], 2, 1), row(2, vec![3, 4, 5], 3, 0)];
    let output = csv(&c, Duration::from_secs(2), &mut rows);
    assert_eq!(HEADER.split(',').count(), output.split(',').count());
    let fields: std::collections::HashMap<_, _> =
        HEADER.split(',').zip(output.split(',')).collect();
    assert_eq!(fields["commands_s"], "2.500");
    assert_eq!(fields["completed"], "6");
    assert_eq!(fields["failed"], "1");
    assert_eq!(fields["p50_ns"], "3");
    assert_eq!(fields["p99_ns"], "100");
}

#[test]
fn exact_mixes_and_deterministic_streams() {
    for (name, writes) in [
        ("get", 0),
        ("set", 100),
        ("read-heavy", 10),
        ("balanced", 50),
        ("write-heavy", 90),
    ] {
        let c = config(&format!("--workload {name}"));
        let p = plan(&c, 0, 100, false);
        assert_eq!(p.iter().filter(|i| **i % 2 == 1).count(), writes);
        assert_eq!(p, plan(&c, 0, 100, false));
        assert_ne!(p, plan(&c, 1, 100, false));
        assert_ne!(p, plan(&c, 0, 100, true));
        let mut other = c;
        other.seed += 1;
        assert_ne!(p, plan(&other, 0, 100, false));
    }
}

#[test]
fn invalid_or_unbounded_configurations_fail_early() {
    for bad in [
        "--clients 0",
        "--workload unknown",
        "--operations 0",
        "--size 0",
        "--warmup -1",
        "--keys 0",
        "--depth 0",
        "--operations 5000000",
        "--port 0",
        "--workload mget --keys 5",
        "--missing",
        "--host not-an-ip",
    ] {
        assert!(
            Config::parse(bad.split_whitespace().map(str::to_owned)).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn unavailable_endpoint_is_an_error() {
    // A just-released ephemeral port can be reassigned to a parallel test.
    // Port zero cannot be the listening port of another test server.
    assert!(Client::connect(SocketAddr::from(([127, 0, 0, 1], 0))).is_err());
}

#[test]
fn reversed_pipeline_and_command_errors_cannot_be_successes() {
    let c = config("--workload get --keys 2 --depth 3");
    let ops = prepare(&c, "test");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::connect(listener.local_addr().unwrap()).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_write_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut wire = Vec::new();
    for i in [2, 0] {
        ferrumdb::protocol::encode(&ops[i].expected, &mut wire).unwrap();
    }
    wire.extend(b"-ERR deliberate\r\n");
    peer.write_all(&wire).unwrap();
    let mut stats = Stats::default();
    exercise(&mut client, &c, &ops, &[0, 2, 0], &mut stats).unwrap();
    assert_eq!((stats.failed, stats.ok, stats.samples.len()), (3, 0, 1));
    assert!(stats.first_error.is_some());
}

#[test]
fn counter_replies_must_advance_in_order() {
    for name in ["shared", "independent"] {
        let c = config(&format!("--workload {name}"));
        let ops = prepare(&c, "test");
        let mut stats = Stats::default();
        for n in [1, 2, 2, 4] {
            stats.observe(&c, 0, &ops[0], Frame::Integer(n));
        }
        assert_eq!(stats.failed, if name == "shared" { 1 } else { 2 });
    }
}

#[test]
fn verifies_every_counter_including_wrong_final_value() {
    let mut c = config("--workload independent --clients 2 --operations 10");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut client = Client::connect(listener.local_addr().unwrap()).unwrap();
    let (peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    thread::scope(|scope| {
        scope.spawn(|| ferrumdb::server::serve(std::iter::once(Ok(peer))).unwrap());
        counters(&mut client, &c, "test", true).unwrap();
        for i in 0..2 {
            client
                .call(vec![b"SET".to_vec(), key("test", i), b"10".to_vec()])
                .unwrap();
        }
        counters(&mut client, &c, "test", false).unwrap();
        c.operations += 1;
        assert!(counters(&mut client, &c, "test", false).is_err());
        client.finish().unwrap();
    });
}
