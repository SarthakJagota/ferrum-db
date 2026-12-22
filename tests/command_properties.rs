//! Differential tests through the wire codec and dispatcher, without sockets.

use ferrumdb::command::execute;
use ferrumdb::protocol::{Frame, IncrementalDecoder, decode, encode};
use ferrumdb::storage::{Store, Value};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed, TestCaseResult};

const KEYS: [&[u8]; 4] = [b"", b"k", b"K", b"\x00\xff\r\n"];
#[derive(Default)]
struct Model {
    slots: [Option<Vec<u8>>; KEYS.len()],
    writes: u64,
    deletions: u64,
    rejections: u64,
    failures: u64,
    peak: usize,
}

impl Model {
    fn put(&mut self, k: usize, v: &[u8]) {
        self.slots[k] = Some(v.to_vec());
        self.writes += 1;
    }

    fn logical_bytes(&self) -> usize {
        KEYS.iter()
            .zip(&self.slots)
            .filter_map(|(key, slot)| slot.as_ref().map(|v| key.len() + v.len()))
            .sum()
    }
}

fn config() -> ProptestConfig {
    let mut config = ProptestConfig::default();
    if matches!(config.rng_seed, RngSeed::Random) {
        config.rng_seed = RngSeed::Fixed(314159);
    }
    config.failure_persistence = Some(Box::new(FileFailurePersistence::WithSource(
        "proptest-regressions",
    )));
    config
}

#[derive(Clone, Debug)]
enum Arithmetic {
    Incr,
    Decr,
    IncrBy(Vec<u8>),
    DecrBy(Vec<u8>),
}

#[derive(Debug)]
enum Step {
    Append(usize, Vec<u8>),
    Strlen(usize),
    Dbsize,
    Arithmetic(usize, Arithmetic),
    Set(usize, Vec<u8>),
    Get(usize),
    Del(Vec<usize>),
    Exists(Vec<usize>),
    Ping(Option<Vec<u8>>),
    Echo(Vec<u8>),
    Conditional(usize, Vec<u8>, bool),
    UnsupportedSet(usize, Vec<u8>),
    Mset(Vec<(usize, Vec<u8>)>),
    Mget(Vec<usize>),
    InvalidMset(Vec<(usize, Vec<u8>)>),
    InvalidDel(Vec<usize>),
}

fn decimal() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        1 => Just(i64::MIN),
        1 => Just(i64::MAX),
        1 => Just(-1),
        1 => Just(0),
        1 => Just(1),
        4 => any::<i64>(),
    ]
    .prop_map(|n| n.to_string().into_bytes())
}

fn invalid_number() -> impl Strategy<Value = Vec<u8>> {
    prop::sample::select(vec![
        b"".as_slice(),
        b"+1",
        b"01",
        b"-0",
        b" 3",
        b"4 ",
        b"1.0",
        b"1e3",
        b"1\0",
        b"\xff",
        b"9223372036854775808",
        b"-9223372036854775809",
    ])
    .prop_map(<[u8]>::to_vec)
}

fn operand() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![6 => decimal(), 2 => invalid_number(), 1 => vec(any::<u8>(), 0..=32)]
}

fn arithmetic() -> impl Strategy<Value = Arithmetic> {
    prop_oneof![
        Just(Arithmetic::Incr),
        Just(Arithmetic::Decr),
        operand().prop_map(Arithmetic::IncrBy),
        operand().prop_map(Arithmetic::DecrBy),
    ]
}

fn payload() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        1 => Just(Vec::new()),
        1 => Just(b"\0\xff\r\n".to_vec()),
        4 => vec(any::<u8>(), 1..=128),
        5 => decimal(),
        2 => invalid_number(),
    ]
}

fn indices() -> impl Strategy<Value = Vec<usize>> {
    vec(0..KEYS.len(), 1..=8)
}

fn pairs() -> impl Strategy<Value = Vec<(usize, Vec<u8>)>> {
    vec((0..KEYS.len(), payload()), 1..=8)
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        6 => (0..KEYS.len(), payload()).prop_map(|(k, v)| Step::Append(k, v)),
        3 => (0..KEYS.len()).prop_map(Step::Strlen),
        2 => Just(()).prop_map(|_| Step::Dbsize),
        10 => (0..KEYS.len(), arithmetic()).prop_map(|(k, op)| Step::Arithmetic(k, op)),
        5 => (0..KEYS.len(), payload()).prop_map(|(k, v)| Step::Set(k, v)),
        3 => (0..KEYS.len()).prop_map(Step::Get),
        2 => indices().prop_map(Step::Del),
        2 => indices().prop_map(Step::Exists),
        1 => proptest::option::of(payload()).prop_map(Step::Ping),
        1 => payload().prop_map(Step::Echo),
        4 => (0..KEYS.len(), payload(), any::<bool>()).prop_map(|(k, v, nx)| Step::Conditional(k, v, nx)),
        1 => (0..KEYS.len(), payload()).prop_map(|(k, v)| Step::UnsupportedSet(k, v)),
        3 => pairs().prop_map(Step::Mset),
        3 => indices().prop_map(Step::Mget),
        1 => pairs().prop_map(Step::InvalidMset),
        1 => indices().prop_map(Step::InvalidDel),
    ]
}

fn bulk(bytes: &[u8]) -> Frame {
    Frame::BulkString(bytes.to_vec())
}

fn request(step: &Step) -> Frame {
    let items = match step {
        Step::Append(k, suffix) => vec![bulk(b"APPEND"), bulk(KEYS[*k]), bulk(suffix)],
        Step::Strlen(k) => vec![bulk(b"strlen"), bulk(KEYS[*k])],
        Step::Dbsize => vec![bulk(b"DbSize")],
        Step::Arithmetic(k, op) => match op {
            Arithmetic::Incr => vec![bulk(b"INCR"), bulk(KEYS[*k])],
            Arithmetic::Decr => vec![bulk(b"decr"), bulk(KEYS[*k])],
            Arithmetic::IncrBy(n) => vec![bulk(b"incRBY"), bulk(KEYS[*k]), bulk(n)],
            Arithmetic::DecrBy(n) => vec![bulk(b"DECRBY"), bulk(KEYS[*k]), bulk(n)],
        },
        Step::Set(k, v) => vec![bulk(b"SET"), bulk(KEYS[*k]), bulk(v)],
        Step::Get(k) => vec![bulk(b"gEt"), bulk(KEYS[*k])],
        Step::Del(keys) | Step::Exists(keys) | Step::InvalidDel(keys) => {
            let mut items = vec![if matches!(step, Step::Exists(_)) {
                bulk(b"EXISTS")
            } else {
                bulk(b"DEL")
            }];
            items.extend(keys.iter().map(|&k| bulk(KEYS[k])));
            if matches!(step, Step::InvalidDel(_)) {
                items.push(Frame::Integer(7));
            }
            items
        }
        Step::Ping(None) => vec![bulk(b"PING")],
        Step::Ping(Some(v)) => vec![bulk(b"Ping"), bulk(v)],
        Step::Echo(v) => vec![bulk(b"ECHO"), bulk(v)],
        Step::Mset(pairs) | Step::InvalidMset(pairs) => {
            let mut items = vec![bulk(b"mSet")];
            for (k, v) in pairs {
                items.extend([bulk(KEYS[*k]), bulk(v)]);
            }
            if matches!(step, Step::InvalidMset(_)) {
                items.push(bulk(b"unpaired"));
            }
            items
        }
        Step::Mget(keys) => {
            let mut items = vec![bulk(b"MgEt")];
            items.extend(keys.iter().map(|&k| bulk(KEYS[k])));
            items
        }
        Step::UnsupportedSet(k, v) => vec![bulk(b"SET"), bulk(KEYS[*k]), bulk(v), bulk(b"GET")],
        Step::Conditional(k, v, nx) => vec![
            bulk(b"SET"),
            bulk(KEYS[*k]),
            bulk(v),
            bulk(if *nx { b"NX" } else { b"XX" }),
        ],
    };
    Frame::Array(items)
}

// The oracle checks a wide decimal round trip instead of inspecting prefixes.
// A sum or difference of two i64 values always fits in i128.
const SIGNED_RANGE: std::ops::RangeInclusive<i128> = i64::MIN as i128..=i64::MAX as i128;

fn model_number(bytes: &[u8]) -> Option<i128> {
    let n: i128 = std::str::from_utf8(bytes).ok()?.parse().ok()?;
    (SIGNED_RANGE.contains(&n) && n.to_string().as_bytes() == bytes).then_some(n)
}

fn model_arithmetic(model: &mut Model, k: usize, op: &Arithmetic) -> Frame {
    let invalid = || Frame::Error("ERR value is not an integer or out of range".into());
    let delta = match op {
        Arithmetic::Incr => 1,
        Arithmetic::Decr => -1,
        Arithmetic::IncrBy(bytes) => match model_number(bytes) {
            Some(n) => n,
            None => return invalid(),
        },
        Arithmetic::DecrBy(bytes) => match model_number(bytes) {
            Some(n) if n == i128::from(i64::MIN) => {
                return Frame::Error("ERR decrement would overflow".into());
            }
            Some(n) => -n,
            None => return invalid(),
        },
    };
    let Some(current) = model.slots[k].as_deref().map_or(Some(0), model_number) else {
        model.failures += 1;
        return invalid();
    };
    let result = current + delta;
    if !SIGNED_RANGE.contains(&result) {
        model.failures += 1;
        return Frame::Error("ERR increment or decrement would overflow".into());
    }
    model.put(k, result.to_string().as_bytes());
    Frame::Integer(result as i64)
}

// Only the generated slot numbers drive this oracle. It never calls Store,
// interprets wire bytes or consults the actual reply.
fn expected(step: &Step, model: &mut Model) -> Frame {
    let reply = match step {
        // Each step supplies at most 128 bytes. Even 48 consecutive appends
        // stay well below the production limit. Narrow limits have a unit property.
        Step::Append(k, suffix) => {
            let mut value = model.slots[*k].clone().unwrap_or_default();
            value.extend_from_slice(suffix);
            model.put(*k, &value);
            Frame::Integer(value.len() as i64)
        }
        Step::Strlen(k) => Frame::Integer(model.slots[*k].as_ref().map_or(0, Vec::len) as i64),
        Step::Dbsize => Frame::Integer(model.slots.iter().flatten().count() as i64),
        Step::Arithmetic(k, op) => model_arithmetic(model, *k, op),
        Step::Set(k, v) => {
            model.put(*k, v);
            Frame::SimpleString("OK".into())
        }
        Step::Get(k) => model.slots[*k]
            .as_deref()
            .map_or(Frame::NullBulkString, bulk),
        Step::Mset(pairs) => {
            for (k, v) in pairs {
                model.put(*k, v);
            }
            Frame::SimpleString("OK".into())
        }
        Step::Mget(keys) => Frame::Array(
            keys.iter()
                .map(|&k| {
                    model.slots[k]
                        .as_deref()
                        .map_or(Frame::NullBulkString, bulk)
                })
                .collect(),
        ),
        Step::Conditional(k, v, nx) => {
            if model.slots[*k].is_none() == *nx {
                model.put(*k, v);
                Frame::SimpleString("OK".into())
            } else {
                model.rejections += 1;
                Frame::NullBulkString
            }
        }
        Step::InvalidMset(_) => {
            Frame::Error("ERR wrong number of arguments for 'mset' command".into())
        }
        Step::Del(keys) => {
            let mut removed = 0;
            for &k in keys {
                if model.slots[k].take().is_some() {
                    model.deletions += 1;
                    removed += 1;
                }
            }
            Frame::Integer(removed)
        }
        Step::Exists(keys) => Frame::Integer(
            keys.iter()
                .map(|&k| i64::from(model.slots[k].is_some()))
                .sum(),
        ),
        Step::Ping(None) => Frame::SimpleString("PONG".into()),
        Step::Ping(Some(v)) | Step::Echo(v) => bulk(v),
        Step::UnsupportedSet(..) => Frame::Error("ERR syntax error".into()),
        Step::InvalidDel(_) => Frame::Error("ERR arguments must be bulk strings".into()),
    };
    model.peak = model.peak.max(model.logical_bytes());
    reply
}

fn compare(store: &mut Store, model: &Model) -> TestCaseResult {
    let slots = &model.slots;
    prop_assert_eq!(store.len(), slots.iter().flatten().count());
    let mut retained_values = 0;
    for (key, slot) in KEYS.iter().zip(slots) {
        let actual = store.get(key).map(|Value::String(v)| v);
        prop_assert_eq!(actual, slot.as_ref());
        if let Some(value) = actual {
            retained_values += value.capacity();
        }
    }
    let stats = store.stats();
    prop_assert_eq!(stats.key_count, store.len());
    prop_assert_eq!(stats.dataset_bytes(), model.logical_bytes());
    prop_assert_eq!(
        stats.value_bytes,
        slots.iter().flatten().map(Vec::len).sum::<usize>()
    );
    prop_assert_eq!(stats.key_bytes, model.logical_bytes() - stats.value_bytes);
    prop_assert_eq!(stats.value_capacity_bytes, retained_values);
    prop_assert_eq!(stats.peak_dataset_bytes, model.peak);
    prop_assert_eq!(stats.successful_writes, model.writes);
    prop_assert_eq!(stats.successful_deletions, model.deletions);
    prop_assert_eq!(stats.rejected_conditional_writes, model.rejections);
    prop_assert_eq!(stats.failed_mutations, model.failures);
    Ok(())
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn fragmented_command_pipelines_match_independent_model(
        steps in vec(step(), 1..=48),
        chunk_size in 1..=256usize,
    ) {
        let mut pipeline = Vec::new();
        for step in &steps {
            encode(&request(step), &mut pipeline)?;
        }
        let mut decoder = IncrementalDecoder::new();
        let mut store = Store::new();
        let mut model = Model::default();
        let mut sequential = Store::new();
        let mut index = 0;
        for mut chunk in pipeline.chunks(chunk_size) {
            while !chunk.is_empty() {
                let (used, frame) = decoder.feed(chunk)?;
                prop_assert!(used > 0 && used <= chunk.len());
                chunk = &chunk[used..];
                if let Some(frame) = frame {
                    prop_assert!(index < steps.len());
                    let step = &steps[index];
                    let before = store.stats();
                    let reply = execute(frame, &mut store);
                    prop_assert_eq!(&reply, &execute(request(step), &mut sequential));
                    let mut wire = Vec::new();
                    encode(&reply, &mut wire)?;
                    let reference = expected(step, &mut model);
                    prop_assert_eq!(decode(&wire)?, Some((reference, wire.len())), "step {}", index);
                    let unchanged = match step {
                        Step::Set(..) | Step::Del(_) | Step::Conditional(..) | Step::Mset(_) | Step::Append(..) => false,
                        Step::Arithmetic(..) => model.writes == before.successful_writes
                            && model.failures == before.failed_mutations,
                        _ => true,
                    };
                    if unchanged {
                        prop_assert_eq!(store.stats(), before);
                    }
                    compare(&mut store, &model)?;
                    compare(&mut sequential, &model)?;
                    index += 1;
                }
            }
        }
        decoder.finish()?;
        prop_assert_eq!(index, steps.len());
    }

    #[test]
    fn append_creates_even_empty_keys_and_preserves_every_prefix(
        k in 0..KEYS.len(),
        suffixes in vec(payload(), 1..=12),
        replacement in payload(),
    ) {
        let mut store = Store::new();
        let mut expected = Vec::new();
        let before = store.stats();
        prop_assert_eq!(execute(request(&Step::Strlen(k)), &mut store), Frame::Integer(0));
        prop_assert_eq!(execute(request(&Step::Dbsize), &mut store), Frame::Integer(0));
        prop_assert_eq!(store.stats(), before);
        for (i, suffix) in suffixes.into_iter().enumerate() {
            expected.extend_from_slice(&suffix);
            let step = Step::Append(k, suffix);
            let len = expected.len() as i64;
            prop_assert_eq!(execute(request(&step), &mut store), Frame::Integer(len));
            let after = store.stats();
            prop_assert_eq!(after.successful_writes, i as u64 + 1);
            prop_assert_eq!(after.value_bytes, expected.len());
            prop_assert_eq!(execute(request(&Step::Strlen(k)), &mut store), Frame::Integer(len));
            prop_assert_eq!(execute(request(&Step::Dbsize), &mut store), Frame::Integer(1));
            prop_assert_eq!(execute(request(&Step::Get(k)), &mut store), bulk(&expected));
            prop_assert_eq!(store.stats(), after);
        }
        let nx = Step::Conditional(k, replacement.clone(), true);
        prop_assert_eq!(execute(request(&nx), &mut store), Frame::NullBulkString);
        prop_assert_eq!(execute(request(&Step::Get(k)), &mut store), bulk(&expected));
        let xx = Step::Conditional(k, replacement.clone(), false);
        prop_assert_eq!(execute(request(&xx), &mut store), Frame::SimpleString("OK".into()));
        prop_assert_eq!(execute(request(&Step::Get(k)), &mut store), bulk(&replacement));
        prop_assert_eq!(execute(request(&Step::Dbsize), &mut store), Frame::Integer(1));
    }

    #[test]
    fn signed_updates_match_wide_arithmetic_and_canonical_bytes(
        key in 0..KEYS.len(),
        initial in proptest::option::of(decimal()),
        amount in decimal(),
        subtract in any::<bool>(),
    ) {
        let mut store = Store::new();
        let mut model = Model::default();
        if let Some(value) = initial {
            let set = Step::Set(key, value);
            prop_assert_eq!(execute(request(&set), &mut store), expected(&set, &mut model));
        }
        let op = if subtract { Arithmetic::DecrBy(amount) } else { Arithmetic::IncrBy(amount) };
        let step = Step::Arithmetic(key, op);
        prop_assert_eq!(execute(request(&step), &mut store), expected(&step, &mut model));
        compare(&mut store, &model)?;
    }

    #[test]
    fn rejected_operands_never_consult_the_stored_value(
        key in 0..KEYS.len(),
        initial in proptest::option::of(payload()),
        invalid in invalid_number(),
    ) {
        let mut store = Store::new();
        if let Some(value) = &initial {
            store.set(KEYS[key].to_vec(), Value::String(value.clone()));
        }
        let before = store.stats();
        for op in [Arithmetic::IncrBy(invalid.clone()), Arithmetic::DecrBy(invalid)] {
            let step = Step::Arithmetic(key, op);
            prop_assert_eq!(execute(request(&step), &mut store),
                            Frame::Error("ERR value is not an integer or out of range".into()));
            prop_assert_eq!(store.stats(), before);
        }
        let minimum = Arithmetic::DecrBy(b"-9223372036854775808".to_vec());
        let step = Step::Arithmetic(key, minimum);
        prop_assert_eq!(execute(request(&step), &mut store),
                        Frame::Error("ERR decrement would overflow".into()));
        prop_assert_eq!(store.stats(), before);
        let old = initial.map(Value::String);
        prop_assert_eq!(store.get(KEYS[key]), old.as_ref());
    }

    #[test]
    fn invalid_del_never_removes_a_valid_prefix(
        values in vec(payload(), KEYS.len()),
        prefix in indices(),
        suffix in vec(0..KEYS.len(), 0..=8),
        invalid in prop_oneof![
            any::<i64>().prop_map(Frame::Integer),
            Just(()).prop_map(|_| Frame::NullBulkString),
            Just(()).prop_map(|_| Frame::Array(vec![])),
            Just(()).prop_map(|_| Frame::SimpleString("key".into())),
        ],
    ) {
        let mut store = Store::new();
        for (i, v) in values.iter().enumerate() {
            let set = request(&Step::Set(i, v.clone()));
            prop_assert_eq!(execute(set, &mut store), Frame::SimpleString("OK".into()));
        }
        let before = store.stats();
        let mut args = vec![bulk(b"DEL")];
        args.extend(prefix.iter().map(|&k| bulk(KEYS[k])));
        args.push(invalid);
        args.extend(suffix.iter().map(|&k| bulk(KEYS[k])));
        prop_assert_eq!(execute(Frame::Array(args), &mut store),
                        Frame::Error("ERR arguments must be bulk strings".into()));
        prop_assert_eq!(store.stats(), before);
        for (i, v) in values.into_iter().enumerate() {
            prop_assert_eq!(execute(request(&Step::Get(i)), &mut store), Frame::BulkString(v));
        }
    }

    #[test]
    fn mset_and_mget_match_ordered_single_commands(
        mut writes in pairs(),
        mut reads in indices(),
        last in payload(),
    ) {
        let mut batch = Store::new();
        let mut singles = Store::new();
        let repeated = writes[0].0;
        writes.push((repeated, last));
        reads.insert(0, repeated);
        reads.push(repeated);
        for (k, v) in &writes {
            let cmd = request(&Step::Set(*k, v.clone()));
            prop_assert_eq!(execute(cmd, &mut singles), Frame::SimpleString("OK".into()));
        }
        prop_assert_eq!(execute(request(&Step::Mset(writes)), &mut batch), Frame::SimpleString("OK".into()));
        for key in KEYS {
            prop_assert_eq!(batch.get(key), singles.get(key));
        }
        let before = batch.stats();
        prop_assert_eq!(before.successful_writes, singles.stats().successful_writes);
        prop_assert_eq!(before.peak_dataset_bytes, before.dataset_bytes());
        let results = reads.iter().map(|&k| execute(request(&Step::Get(k)), &mut singles)).collect();
        prop_assert_eq!(execute(request(&Step::Mget(reads)), &mut batch), Frame::Array(results));
        prop_assert_eq!(batch.stats(), before);
    }

    #[test]
    fn conditions_apply_exactly_on_matching_membership(
        key in 0..KEYS.len(),
        initial in proptest::option::of(payload()),
        candidate in payload(),
        nx in any::<bool>(),
    ) {
        let mut store = Store::new();
        if let Some(v) = &initial {
            store.set(KEYS[key].to_vec(), Value::String(v.clone()));
        }
        let before = store.stats();
        let applied = if nx { initial.is_none() } else { initial.is_some() };
        let cmd = request(&Step::Conditional(key, candidate.clone(), nx));
        let reply = execute(cmd, &mut store);
        if applied {
            prop_assert_eq!(reply, Frame::SimpleString("OK".into()));
            let stored = Value::String(candidate);
            prop_assert_eq!(store.get(KEYS[key]), Some(&stored));
            prop_assert_eq!(store.stats().successful_writes, before.successful_writes + 1);
            prop_assert_eq!(store.stats().rejected_conditional_writes, 0);
        } else {
            prop_assert_eq!(reply, Frame::NullBulkString);
            let old = initial.map(Value::String);
            prop_assert_eq!(store.get(KEYS[key]), old.as_ref());
            let mut expected = before;
            expected.rejected_conditional_writes += 1;
            // The underlying map can reserve space even when an entry is occupied.
            expected.map_capacity = store.stats().map_capacity;
            prop_assert_eq!(store.stats(), expected);
        }
    }

    #[test]
    fn invalid_mset_after_valid_pairs_preserves_all_data(
        writes in pairs(),
        values in vec(payload(), KEYS.len()),
        odd in any::<bool>(),
    ) {
        let mut store = Store::new();
        for (key, value) in KEYS.iter().zip(&values) {
            store.set(key.to_vec(), Value::String(value.clone()));
        }
        let before = store.stats();
        let Frame::Array(mut items) = request(&Step::InvalidMset(writes)) else { unreachable!() };
        let error = if odd {
            "ERR wrong number of arguments for 'mset' command"
        } else {
            items.push(Frame::NullBulkString);
            "ERR arguments must be bulk strings"
        };
        prop_assert_eq!(execute(Frame::Array(items), &mut store), Frame::Error(error.into()));
        prop_assert_eq!(store.stats(), before);
        for (key, v) in KEYS.iter().zip(values) {
            let stored = Value::String(v);
            prop_assert_eq!(store.get(key), Some(&stored));
        }
    }
}
