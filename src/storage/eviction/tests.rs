use super::*;
use crate::command::execute;
use crate::protocol::Frame;
use crate::storage::expiration::{SetCondition, SetExpiry};
use crate::storage::{StorageStats, Value};
use EvictionPolicy::*;
use std::sync::atomic::Ordering::Relaxed;

fn send(store: &mut Store, args: &[&[u8]]) -> Frame {
    let args = args.iter().map(|arg| Frame::BulkString(arg.to_vec()));
    execute(Frame::Array(args.collect()), store)
}

fn run(store: &mut Store, command: &str) -> Frame {
    let args: Vec<_> = command.split(' ').map(str::as_bytes).collect();
    send(store, &args)
}

fn ok(store: &mut Store, command: &str) {
    assert_eq!(
        run(store, command),
        Frame::SimpleString("OK".into()),
        "{command}"
    );
}

fn oom(store: &mut Store, command: &str) {
    let reply = run(store, command);
    assert!(
        matches!(&reply, Frame::Error(message) if message.starts_with("OOM ")),
        "{command}: {reply:?}"
    );
}

fn store(limit: usize, policy: EvictionPolicy) -> Store {
    let mut store = Store::new();
    store.manual_clock(100, 0);
    store.set_memory_policy(limit, policy);
    store
}

/// Sorted keys, read without touching any access metadata.
fn keys(store: &Store) -> String {
    let mut keys: Vec<_> = store.entries.keys().map(|k| k.escape_ascii()).collect();
    keys.sort_by_key(ToString::to_string);
    keys.iter().map(|k| format!("{k} ")).collect()
}

/// Recompute every total and index from the primary map.
fn check(store: &Store) {
    let stats = store.stats();
    let volatile = |(key, entry): (&Vec<u8>, &Entry)| {
        entry
            .expires_at
            .map_or(0, |_| key.len() + entry.value.len())
    };
    assert_eq!(
        stats.volatile_bytes,
        store.entries.iter().map(volatile).sum::<usize>()
    );
    assert_eq!(
        stats.dataset_bytes(),
        store.entries.iter().map(|(k, e)| e.bytes(k)).sum::<usize>()
    );
    let mut indexed: Vec<_> = store.access.records().into_iter().map(|(_, k)| k).collect();
    indexed.sort_unstable();
    let mut expected: Vec<_> = store.entries.keys().map(Vec::as_slice).collect();
    expected.sort_unstable();
    if store.access.enabled() {
        assert_eq!(indexed, expected);
    } else {
        assert!(indexed.is_empty());
    }
    assert_eq!(store.deadlines.records().count(), stats.volatile_keys);
}

#[test]
fn policy_names_round_trip_without_ascii_case() {
    for policy in EvictionPolicy::ALL {
        assert_eq!(EvictionPolicy::from_name(policy.name()), Some(policy));
        let upper = policy.name().to_uppercase();
        assert_eq!(EvictionPolicy::from_name(&upper), Some(policy));
    }
    for unknown in ["", "lru", "volatile-lru", "allkeys-random", "allkeys-lru "] {
        assert_eq!(EvictionPolicy::from_name(unknown), None);
    }
}

#[test]
fn lru_evicts_the_least_recently_used_key() {
    let mut s = store(6, AllKeysLru);
    ok(&mut s, "MSET a 1 b 2 c 3");
    run(&mut s, "GET a");
    ok(&mut s, "SET d 4");
    assert_eq!(keys(&s), "a c d ");
    ok(&mut s, "SET c 5");
    ok(&mut s, "SET e 6");
    assert_eq!(keys(&s), "c d e ");
    assert_eq!(s.stats().evicted_keys, 2);
    assert_eq!(s.stats().successful_deletions, 0);
    assert_eq!(s.stats().expired_keys, 0);
    check(&s);
}

#[test]
fn commands_count_as_accesses_exactly_when_redis_looks_up_with_touch() {
    // Key a starts as the next victim. A command that uses it saves it.
    let used = [
        "GET a",
        "MGET b a",
        "STRLEN a",
        "SET a 1",
        "SET a 9 NX",
        "SET a 1 XX",
        "SET a 1 KEEPTTL",
        "MSET a 1",
        "INCR a",
        "APPEND a ",
        "EXPIRE a 60",
        "EXPIRE a 60 XX",
        "PERSIST a",
    ];
    let unused = [
        "EXISTS a",
        "TTL a",
        "PTTL a",
        "DBSIZE",
        "INFO",
        "PING",
        "GET",
        "SET a",
        "INCRBY a x",
    ];
    for command in used {
        let mut s = store(4, AllKeysLru);
        ok(&mut s, "MSET a 1 b 2");
        run(&mut s, command);
        assert_eq!(
            s.access.victims().next(),
            Some(b"b".as_slice()),
            "{command}"
        );
        check(&s);
    }
    for command in unused {
        let mut s = store(4, AllKeysLru);
        ok(&mut s, "MSET a 1 b 2");
        run(&mut s, command);
        assert_eq!(
            s.access.victims().next(),
            Some(b"a".as_slice()),
            "{command}"
        );
    }
    // A stored value that is not an integer was still looked up.
    let mut s = store(4, AllKeysLru);
    ok(&mut s, "MSET a x b 2");
    assert!(matches!(run(&mut s, "INCR a"), Frame::Error(_)));
    assert_eq!(s.access.victims().next(), Some(b"b".as_slice()));
    // Redis rejects an OOM write before looking up its key.
    oom(&mut s, "SET b 12345");
    assert_eq!(s.access.victims().next(), Some(b"b".as_slice()));
}

#[test]
fn lfu_evicts_the_lowest_count_and_breaks_ties_by_recency() {
    let mut s = store(6, AllKeysLfu);
    ok(&mut s, "MSET a 1 b 2 c 3");
    for command in ["GET a", "GET a", "GET c", "GET b"] {
        run(&mut s, command);
    }
    // b and c were both used twice, and c longer ago.
    ok(&mut s, "SET d 4");
    assert_eq!(keys(&s), "a b d ");
    // d is newer than b but has been used less often.
    ok(&mut s, "SET e 5");
    assert_eq!(keys(&s), "a b e ");
    check(&s);
}

#[test]
fn lfu_aging_lets_a_new_working_set_displace_an_old_one() {
    let mut s = store(4, AllKeysLfu);
    s.access.set_aging_floor(20);
    ok(&mut s, "SET a 1");
    for _ in 0..18 {
        run(&mut s, "GET a");
    }
    ok(&mut s, "SET b 1");
    assert_eq!(s.access.records(), [(1, b"b".as_slice()), (19, b"a")]);
    for _ in 0..60 {
        run(&mut s, "GET b");
    }
    assert_eq!(s.access.victims().next(), Some(b"a".as_slice()));
    ok(&mut s, "SET c 1");
    assert_eq!(keys(&s), "b c ");
}

#[test]
fn volatile_ttl_evicts_the_nearest_deadline_then_the_lowest_key() {
    let mut s = store(8, VolatileTtl);
    ok(&mut s, "SET keep 1");
    ok(&mut s, "SET z 1 PX 500");
    assert_eq!(s.stats().dataset_bytes(), 7);
    oom(&mut s, "SET big 123456");
    assert_eq!(keys(&s), "keep z ");
    ok(&mut s, "SET y 1 PX 900");
    assert_eq!(keys(&s), "keep y ");

    let mut s = store(6, VolatileTtl);
    for key in ["b", "a", "c"] {
        ok(&mut s, &format!("SET {key} 1 PXAT 700"));
    }
    ok(&mut s, "SET d 1 PXAT 800");
    assert_eq!(keys(&s), "b c d ");
    ok(&mut s, "SET e 1");
    assert_eq!(keys(&s), "c d e ");
    // Neither recency nor frequency matters, and no access index exists.
    run(&mut s, "GET c");
    ok(&mut s, "SET f 1");
    assert_eq!(keys(&s), "d e f ");
    assert_eq!(s.stats().eviction_index_entries, 0);
    check(&s);
}

#[test]
fn volatile_ttl_without_candidates_behaves_like_noeviction() {
    for policy in [NoEviction, VolatileTtl] {
        let mut s = store(4, policy);
        ok(&mut s, "MSET a 1 b 2");
        let before = s.stats();
        oom(&mut s, "SET c 3");
        assert_eq!(
            s.stats(),
            StorageStats {
                memory_rejections: 1,
                ..before
            }
        );
    }
    // The only volatile key is the target itself.
    let mut s = store(4, VolatileTtl);
    ok(&mut s, "SET a 1 PX 50");
    ok(&mut s, "SET b 2");
    oom(&mut s, "SET a 123 KEEPTTL");
    assert_eq!(run(&mut s, "PTTL a"), Frame::Integer(50));
    assert_eq!(s.stats().evicted_keys, 0);
}

#[test]
fn impossible_writes_evict_nothing_and_leave_the_order_alone() {
    for policy in [AllKeysLru, AllKeysLfu, VolatileTtl] {
        let mut s = store(8, policy);
        for key in ["a", "b", "c", "d"] {
            ok(&mut s, &format!("SET {key} 1 PX 500"));
        }
        let before = s.stats();
        let order: Vec<_> = s.access.victims().map(<[u8]>::to_vec).collect();
        for command in [
            "SET x 12345678",
            "SET a 12345678",
            "SET x 12345678 PX 5",
            "APPEND a 1234567",
            "APPEND x 12345678",
            "INCRBY xxxxxxxx 1",
            "MSET a 1234 b 123",
            "MSET x 1234 y 123",
        ] {
            oom(&mut s, command);
        }
        assert_eq!(
            s.stats(),
            StorageStats {
                memory_rejections: 8,
                ..before
            }
        );
        assert!(s.access.victims().eq(order.iter().map(Vec::as_slice)));
        // The largest write that does fit replaces everything else.
        ok(&mut s, "SET x 1234567");
        assert_eq!(keys(&s), "x ");
        assert_eq!(s.stats().evicted_keys, 4);
        check(&s);
    }
}

#[test]
fn failed_conditions_and_invalid_commands_never_evict() {
    for policy in [AllKeysLru, AllKeysLfu, VolatileTtl] {
        let mut s = store(4, policy);
        ok(&mut s, "SET a x PX 500");
        ok(&mut s, "SET b y PX 500");
        assert_eq!(run(&mut s, "SET a 123 NX"), Frame::NullBulkString);
        assert_eq!(run(&mut s, "SET c 123 XX"), Frame::NullBulkString);
        for command in ["INCR a", "SET c 123 PX 0", "SET c 1 NX XX", "MSET c 1 d"] {
            assert!(matches!(run(&mut s, command), Frame::Error(_)), "{command}");
        }
        // An accepted deadline in the past stores nothing, so needs no room.
        ok(&mut s, "SET c 123 PXAT 1");
        assert_eq!(s.stats().evicted_keys, 0);
        assert_eq!(s.stats().memory_rejections, 0);
        assert_eq!(keys(&s), "a b ");
    }
}

#[test]
fn growing_a_target_that_is_the_best_victim_evicts_another_key() {
    for policy in [AllKeysLru, AllKeysLfu, VolatileTtl] {
        for command in ["SET a 111 XX KEEPTTL", "APPEND a 11", "INCRBY a 110"] {
            let mut s = store(6, policy);
            for (key, ttl) in [("a", 10), ("b", 20), ("c", 30)] {
                ok(&mut s, &format!("SET {key} 1 PX {ttl}"));
            }
            assert!(!matches!(run(&mut s, command), Frame::Error(_)));
            assert_eq!(keys(&s), "a c ", "{policy:?} {command}");
            assert_eq!(s.entries[b"a".as_slice()].value.len(), 3);
            assert_eq!(run(&mut s, "PTTL a"), Frame::Integer(10));
            assert_eq!(s.stats().dataset_bytes(), 6);
            check(&s);
        }
    }
}

#[test]
fn mset_protects_all_targets_and_commits_as_a_unit() {
    for policy in [AllKeysLru, AllKeysLfu, VolatileTtl] {
        let mut s = store(10, policy);
        for (key, ttl) in [("a", 10), ("b", 20), ("c", 30), ("d", 40), ("e", 50)] {
            ok(&mut s, &format!("SET {key} 1 PX {ttl}"));
        }
        // a and c are targets, so the victims are b and d. The oversized
        // first value of a never counts because its last value wins.
        ok(&mut s, "MSET a 123456789 c 22 x 3 a 11");
        assert_eq!(keys(&s), "a c e x ", "{policy:?}");
        assert_eq!(s.stats().dataset_bytes(), 10);
        assert_eq!(s.stats().evicted_keys, 2);
        assert_eq!(s.get(b"a"), Some(&Value::String(b"11".to_vec())));
        check(&s);
    }
}

#[test]
fn many_victims_leave_only_what_is_needed() {
    for policy in [AllKeysLru, AllKeysLfu, VolatileTtl] {
        let mut s = store(3000, policy);
        for n in 0..1000u32 {
            ok(&mut s, &format!("SET {n:02x} 1 PX {}", 1000 + n));
        }
        let survivors = s.stats().key_count;
        let value = "v".repeat(1500);
        ok(&mut s, &format!("SET big {value}"));
        let stats = s.stats();
        assert!(stats.dataset_bytes() <= 3000 && stats.dataset_bytes() > 2995);
        assert!(survivors - stats.key_count > 300);
        assert!(s.entries.contains_key(b"3e7".as_slice()));
        assert_eq!(stats.expired_keys, 0);
        check(&s);
    }
}

#[test]
fn binary_and_empty_keys_are_evicted_byte_for_byte() {
    let mut s = store(7, AllKeysLru);
    for key in [b"\0".as_slice(), b"\xff\r\n", b"\0\0"] {
        assert_eq!(
            send(&mut s, &[b"SET", key, b""]),
            Frame::SimpleString("OK".into())
        );
    }
    ok(&mut s, "SET k 1");
    assert_eq!(keys(&s), "\\x00\\x00 \\xff\\r\\n k ");

    // The empty key with an empty value frees nothing, so it is passed over.
    let mut s = store(4, AllKeysLru);
    assert_eq!(
        send(&mut s, &[b"SET", b"", b""]),
        Frame::SimpleString("OK".into())
    );
    ok(&mut s, "MSET a 1 b 2");
    ok(&mut s, "SET c 3");
    assert_eq!(keys(&s), " b c ");
    ok(&mut s, "SET d 456");
    assert_eq!(keys(&s), " d ");
    assert_eq!(send(&mut s, &[b"APPEND", b"", b"x"]), Frame::Integer(1));
    assert_eq!(keys(&s), " ");
    check(&s);
}

#[test]
fn due_keys_go_before_live_keys_and_count_as_expired() {
    for policy in [AllKeysLru, AllKeysLfu, VolatileTtl] {
        let mut s = store(80, policy);
        let clock = s.manual_clock(100, 0);
        // More due keys than one pressure batch, written after a live key
        // that every policy would otherwise prefer or consider.
        ok(&mut s, "SET li ve PXAT 900");
        for n in 10..29 {
            ok(&mut s, &format!("SET {n} xx PXAT 200"));
        }
        assert_eq!(s.stats().dataset_bytes(), 80);
        clock.store(200, Relaxed);
        ok(&mut s, &format!("SET big {}", "x".repeat(71)));
        assert_eq!(keys(&s), "big li ", "{policy:?}");
        assert_eq!(s.stats().memory_pressure_expirations, 19);
        assert_eq!(s.stats().expired_keys, 19);
        assert_eq!(s.stats().evicted_keys, 0);
        check(&s);
    }
}

#[test]
fn every_removal_path_cleans_the_access_index() {
    for policy in [AllKeysLru, AllKeysLfu] {
        let mut s = store(100, policy);
        let clock = s.manual_clock(100, 0);
        ok(&mut s, "MSET a 1 b 2 c 3 d 4 e 5");
        run(&mut s, "DEL a missing a");
        run(&mut s, "PEXPIRE b 0");
        run(&mut s, "PEXPIRE c 10");
        run(&mut s, "PEXPIRE d 10");
        check(&s);
        clock.store(110, Relaxed);
        assert_eq!(run(&mut s, "GET c"), Frame::NullBulkString);
        assert_eq!(s.expire_due(10), Ok(1));
        assert_eq!(s.stats().eviction_index_entries, 1);
        check(&s);
        s.clear();
        assert_eq!(s.stats().eviction_index_entries, 0);
        assert_eq!(s.stats().eviction_index_key_capacity_bytes, 0);
        ok(&mut s, "SET a 1");
        assert_eq!(s.stats().eviction_index_entries, 1);
        check(&s);
    }
}

#[test]
fn metadata_is_bounded_by_live_keys_under_endless_insertion() {
    for policy in [AllKeysLru, AllKeysLfu] {
        let mut s = store(80, policy);
        for n in 0..20_000u32 {
            ok(&mut s, &format!("SET {n:05} 123 PX 100000"));
        }
        assert_eq!(s.stats().key_count, 10);
        assert_eq!(s.stats().evicted_keys, 19_990);
        assert_eq!(s.stats().eviction_index_key_capacity_bytes, 50);
        assert_eq!(s.stats().expiration_index_entries, 10);
        assert!(s.access.slots() <= 11);
        check(&s);
    }
}

#[test]
fn installing_a_policy_indexes_existing_keys_and_can_be_disabled() {
    let mut s = Store::new();
    for key in ["c", "a", "b"] {
        ok(&mut s, &format!("SET {key} 1"));
    }
    s.set_memory_policy(4, AllKeysLru);
    check(&s);
    // Over budget after a restart: reads, neutral and shrinking writes do
    // not evict. The next growing write repairs the whole overage.
    run(&mut s, "GET a");
    ok(&mut s, "SET c 2");
    assert_eq!((s.stats().evicted_keys, s.stats().key_count), (0, 3));
    ok(&mut s, "SET d 1");
    assert_eq!(keys(&s), "c d ");
    s.set_memory_policy(0, AllKeysLru);
    check(&s);
    ok(&mut s, "MSET e 1 f 1");
    run(&mut s, "DEL c");
    s.set_memory_policy(100, AllKeysLfu);
    assert_eq!(s.stats().eviction_index_entries, 3);
    check(&s);
}

/// Manual measurement: `cargo test --release --lib eviction_cost -- --ignored --nocapture`
#[test]
#[ignore = "prints timings and asserts no thresholds"]
fn eviction_cost_by_dataset_size() {
    use std::time::Instant;
    const OPERATIONS: usize = 200_000;
    println!("policy keys get_ns evicting_set_ns rejected_set_ns (median of 5)");
    for policy in EvictionPolicy::ALL {
        for count in [1_000usize, 10_000, 100_000] {
            let mut s = Store::new();
            s.set_memory_policy(count * 40, policy);
            let key = |n: usize| format!("{n:08}").into_bytes();
            let fill = |s: &mut Store, n: usize| {
                s.set_with_options(
                    key(n),
                    Value::String(vec![0; 32]),
                    SetCondition::Always,
                    SetExpiry::At(i64::MAX - n as i64),
                )
                .is_ok_and(|applied| applied)
            };
            assert!((0..count).all(|n| fill(&mut s, n)));
            let mut next = count;
            let mut samples = [const { Vec::new() }; 3];
            for _ in 0..5 {
                // Visit keys in a scattered but repeatable order.
                let live = next - count;
                let keys: Vec<_> = (0..OPERATIONS)
                    .map(|n| key(live + n * 7919 % count))
                    .collect();
                let began = Instant::now();
                for key in &keys {
                    std::hint::black_box(s.get(key));
                }
                samples[0].push(began.elapsed());
                let began = Instant::now();
                for n in next..next + OPERATIONS {
                    std::hint::black_box(fill(&mut s, n));
                }
                samples[1].push(began.elapsed());
                if policy != NoEviction {
                    next += OPERATIONS;
                }
                let huge = count * 40 + 1;
                let began = Instant::now();
                for _ in 0..OPERATIONS {
                    let fits = s.check_value_memory(b"x", huge, None);
                    assert!(std::hint::black_box(fits).is_err());
                }
                samples[2].push(began.elapsed());
            }
            let [get, set, rejected] = samples.map(|mut times| {
                times.sort_unstable();
                times[2].as_nanos() / OPERATIONS as u128
            });
            println!("{} {count} {get} {set} {rejected}", policy.name());
        }
    }
}
