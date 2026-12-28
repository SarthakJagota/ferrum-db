//! Manual timings of the stages a command passes through. Compiled for tests
//! only, so `benchmarks/final_runner.py` can add this file to an older tree.
//! `cargo test --release --lib hot_paths -- --ignored --nocapture --test-threads=1`
use super::*;
use std::hint::black_box;
use std::time::SystemTime;

const KEYS: usize = 10_000;
const SAMPLES: usize = 9;

fn key(n: usize) -> Vec<u8> {
    format!("b0123456789abcdef:{n:06}").into_bytes()
}

// A scattered but repeatable visiting order.
fn visit(n: usize) -> usize {
    n * 7919 % KEYS
}

fn frame(parts: &[&[u8]]) -> Frame {
    Frame::Array(
        parts
            .iter()
            .map(|p| Frame::BulkString(p.to_vec()))
            .collect(),
    )
}

/// Time `operations` prepared inputs per sample and print the nanoseconds per
/// operation. Inputs are built outside the timed region, outputs are dropped inside.
fn time<T>(
    stage: &str,
    size: usize,
    operations: usize,
    input: impl Fn(usize) -> T,
    mut run: impl FnMut(T),
) {
    let mut samples: Vec<f64> = (0..=SAMPLES)
        .map(|_| {
            let inputs: Vec<T> = (0..operations).map(&input).collect();
            let began = Instant::now();
            for input in inputs {
                run(input);
            }
            began.elapsed().as_nanos() as f64 / operations as f64
        })
        .skip(1)
        .collect();
    samples.sort_by(f64::total_cmp);
    println!(
        "HOT {stage},{size},{:.1},{:.1},{:.1}",
        samples[SAMPLES / 2],
        samples[0],
        samples[SAMPLES - 1]
    );
}

fn set(n: usize, size: usize, volatile: bool) -> Frame {
    let (key, value) = (key(n), vec![b'x'; size]);
    if volatile {
        // Relative times give most rewrites a new deadline, as real caches do.
        frame(&[b"SET", &key, &value, b"PX", b"600000"])
    } else {
        frame(&[b"SET", &key, &value])
    }
}

fn filled(size: usize, volatile: bool, limit: usize, policy: EvictionPolicy) -> ServerState {
    let mut state = ServerState::new(ShutdownHandle::new(1));
    state.store.set_memory_policy(limit, policy);
    for n in 0..KEYS {
        assert!(!matches!(
            state.execute(set(n, size, volatile)),
            Frame::Error(_)
        ));
    }
    state
}

fn run_commands(state: &mut ServerState, request: Frame) {
    let reply = state.execute(request);
    debug_assert!(!matches!(reply, Frame::Error(_)));
    black_box(reply);
}

#[test]
#[ignore = "prints timings and asserts no thresholds"]
fn protocol_and_clock_stages() {
    let wire = |request: Frame| {
        let mut bytes = Vec::new();
        encode(&request, &mut bytes).unwrap();
        bytes
    };
    let mut decoder = IncrementalDecoder::new();
    time(
        "decode_get",
        64,
        20_000,
        |n| wire(frame(&[b"GET", &key(visit(n))])),
        |bytes| drop(black_box(decoder.feed(&bytes).unwrap())),
    );
    for size in [64, 1024] {
        time(
            "decode_set",
            size,
            20_000,
            |n| wire(set(visit(n), size, false)),
            |bytes| drop(black_box(decoder.feed(&bytes).unwrap())),
        );
    }
    let mut output = Vec::new();
    for size in [64, 1024, 16384] {
        time(
            "encode_bulk",
            size,
            2_000,
            |_| Frame::BulkString(vec![b'x'; size]),
            |reply| {
                output.clear();
                encode(&reply, &mut output).unwrap();
                black_box(&output);
            },
        );
    }
    time(
        "wall_clock",
        0,
        20_000,
        |_| (),
        |()| {
            black_box(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)).unwrap();
        },
    );
}

#[test]
#[ignore = "prints timings and asserts no thresholds"]
fn command_stages() {
    use EvictionPolicy::{AllKeysLfu, AllKeysLru, NoEviction, VolatileTtl};
    let get = |n: usize| frame(&[b"GET", &key(visit(n))]);
    let write = |volatile| move |n: usize| set(visit(n), 64, volatile);

    let mut state = filled(64, false, 0, NoEviction);
    time("get_persistent", 64, 20_000, get, |r| {
        run_commands(&mut state, r)
    });
    time("set_persistent", 64, 20_000, write(false), |r| {
        run_commands(&mut state, r)
    });
    run_commands(
        &mut state,
        frame(&[b"SET", b"one-volatile", b"v", b"EX", b"600"]),
    );
    time("get_beside_one_volatile", 64, 20_000, get, |r| {
        run_commands(&mut state, r)
    });
    time("set_beside_one_volatile", 64, 20_000, write(false), |r| {
        run_commands(&mut state, r)
    });

    let mut state = filled(64, true, 0, NoEviction);
    time("get_volatile", 64, 20_000, get, |r| {
        run_commands(&mut state, r)
    });
    time("set_volatile", 64, 20_000, write(true), |r| {
        run_commands(&mut state, r)
    });

    let fits = KEYS * 200;
    for (name, policy) in [
        ("noeviction", NoEviction),
        ("lru", AllKeysLru),
        ("lfu", AllKeysLfu),
    ] {
        let mut state = filled(64, false, fits, policy);
        time(&format!("get_budget_{name}"), 64, 20_000, get, |r| {
            run_commands(&mut state, r)
        });
        time(
            &format!("set_budget_{name}"),
            64,
            20_000,
            write(false),
            |r| run_commands(&mut state, r),
        );
    }
    for (name, policy) in [
        ("lru", AllKeysLru),
        ("lfu", AllKeysLfu),
        ("volatile_ttl", VolatileTtl),
    ] {
        let volatile = policy == VolatileTtl;
        // Half of the key space fits, so a cyclic scan always misses.
        let mut state = filled(64, volatile, KEYS * 88 / 2, policy);
        time(
            &format!("set_evicting_{name}"),
            64,
            20_000,
            write(volatile),
            |r| run_commands(&mut state, r),
        );
    }
}

#[test]
#[ignore = "prints timings and asserts no thresholds"]
fn cleanup_stage() {
    // The timed input is an already due store. Every cycle removes all of it.
    time(
        "active_cleanup_128",
        64,
        100,
        |_| {
            let mut state = ServerState::new(ShutdownHandle::new(1));
            for n in 0..128 {
                let request = frame(&[b"SET", &key(n), &[b'x'; 64], b"PX", b"1"]);
                state.execute(request);
            }
            thread::sleep(Duration::from_millis(2));
            state
        },
        |mut state| {
            state.expire_due(128);
            assert_eq!(state.store.len(), 0);
        },
    );
}

#[test]
#[ignore = "prints timings and asserts no thresholds"]
fn journal_stages() {
    let directory = std::env::temp_dir().join(format!("ferrumdb-hot-{}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    for (policy, sizes, operations) in [
        (FsyncPolicy::No, [64, 4096, 65536].as_slice(), 500),
        (FsyncPolicy::Always, [64].as_slice(), 20),
    ] {
        for &size in sizes {
            let path = directory.join(format!("{}-{size}", policy.name()));
            let mut state = ServerState::new(ShutdownHandle::new(1));
            let (aof, store) = Aof::open(AofConfig {
                path,
                policy,
                recovery: crate::persistence::RecoveryPolicy::Strict,
            })
            .unwrap();
            state.store = store;
            state.aof = Some(aof);
            time(
                &format!("set_journal_{}", policy.name()),
                size,
                operations,
                |n| set(n % 100, size, false),
                |request| run_commands(&mut state, request),
            );
            assert!(!state.runtime.persistence.failed);
        }
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
#[ignore = "prints timings and asserts no thresholds"]
fn engine_and_socket_stages() {
    for (name, engine) in [
        ("handoff_mutex", Engine::Mutex),
        (
            "handoff_dedicated",
            Engine::Dedicated {
                queue_capacity: DEFAULT_CAPACITY,
            },
        ),
    ] {
        let state = ServerState::new(ShutdownHandle::new(1));
        let db = Database::with_state(engine, state).unwrap();
        let mut worker = db.worker().unwrap();
        #[cfg(feature = "lock-metrics")]
        let mut timings = metrics::WorkerTimings::new(0);
        time(
            name,
            0,
            5_000,
            |_| frame(&[b"PING"]),
            |request| {
                let reply = worker.execute(
                    request,
                    #[cfg(feature = "lock-metrics")]
                    &mut timings,
                );
                black_box(reply.unwrap());
            },
        );
        drop(worker);
        db.finish().unwrap();
    }

    // The operating system's price for the calls around each reply.
    let listener = bind("127.0.0.1:0").unwrap();
    let mut socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    let reader = thread::spawn(move || {
        let mut buffer = vec![0; 1 << 20];
        while peer.read(&mut buffer).unwrap() != 0 {}
    });
    time(
        "socket_mode_pair",
        0,
        2_000,
        |_| (),
        |()| {
            socket.set_nonblocking(true).unwrap();
            socket.set_nonblocking(false).unwrap();
        },
    );
    for size in [70, 1120] {
        time(
            "socket_send",
            size,
            2_000,
            |_| vec![b'x'; size],
            |bytes| socket.write_all(&bytes).unwrap(),
        );
    }
    drop(socket);
    reader.join().unwrap();
}
