//! Differential tests through the wire codec and dispatcher, without sockets.

use ferrumdb::command::execute;
use ferrumdb::protocol::{Frame, IncrementalDecoder, decode, encode};
use ferrumdb::storage::{Store, Value};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::test_runner::{FileFailurePersistence, RngSeed, TestCaseResult};

const KEYS: [&[u8]; 4] = [b"", b"k", b"K", b"\x00\xff\r\n"];
type Model = [Option<Vec<u8>>; KEYS.len()];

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

#[derive(Debug)]
enum Step {
    Set(usize, Vec<u8>),
    Get(usize),
    Del(Vec<usize>),
    Exists(Vec<usize>),
    Ping(Option<Vec<u8>>),
    Echo(Vec<u8>),
    UnsupportedSet(usize, Vec<u8>, bool),
    InvalidDel(Vec<usize>),
}

fn payload() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        1 => Just(Vec::new()),
        1 => Just(b"\0\xff\r\n".to_vec()),
        4 => vec(any::<u8>(), 1..=128),
    ]
}

fn indices() -> impl Strategy<Value = Vec<usize>> {
    vec(0..KEYS.len(), 1..=8)
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        5 => (0..KEYS.len(), payload()).prop_map(|(k, v)| Step::Set(k, v)),
        3 => (0..KEYS.len()).prop_map(Step::Get),
        2 => indices().prop_map(Step::Del),
        2 => indices().prop_map(Step::Exists),
        1 => proptest::option::of(payload()).prop_map(Step::Ping),
        1 => payload().prop_map(Step::Echo),
        1 => (0..KEYS.len(), payload(), any::<bool>()).prop_map(|(k, v, nx)| Step::UnsupportedSet(k, v, nx)),
        1 => indices().prop_map(Step::InvalidDel),
    ]
}

fn bulk(bytes: &[u8]) -> Frame {
    Frame::BulkString(bytes.to_vec())
}

fn request(step: &Step) -> Frame {
    let items = match step {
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
        Step::UnsupportedSet(k, v, nx) => vec![
            bulk(b"SET"),
            bulk(KEYS[*k]),
            bulk(v),
            bulk(if *nx { b"NX" } else { b"XX" }),
        ],
    };
    Frame::Array(items)
}

// Only the generated slot numbers drive this oracle. It never calls Store,
// interprets wire bytes or consults the actual reply.
fn expected(step: &Step, slots: &mut Model) -> Frame {
    match step {
        Step::Set(k, v) => {
            slots[*k] = Some(v.clone());
            Frame::SimpleString("OK".into())
        }
        Step::Get(k) => slots[*k].as_deref().map_or(Frame::NullBulkString, bulk),
        Step::Del(keys) => {
            let mut removed = 0;
            for &k in keys {
                if slots[k].take().is_some() {
                    removed += 1;
                }
            }
            Frame::Integer(removed)
        }
        Step::Exists(keys) => {
            Frame::Integer(keys.iter().map(|&k| i64::from(slots[k].is_some())).sum())
        }
        Step::Ping(None) => Frame::SimpleString("PONG".into()),
        Step::Ping(Some(v)) | Step::Echo(v) => bulk(v),
        Step::UnsupportedSet(..) => {
            Frame::Error("ERR wrong number of arguments for 'set' command".into())
        }
        Step::InvalidDel(_) => Frame::Error("ERR arguments must be bulk strings".into()),
    }
}

fn compare(store: &Store, slots: &Model) -> TestCaseResult {
    prop_assert_eq!(store.len(), slots.iter().flatten().count());
    let mut bytes = 0;
    for (key, slot) in KEYS.iter().zip(slots) {
        let actual = store.get(key).map(|Value::String(v)| v);
        prop_assert_eq!(actual, slot.as_ref());
        if let Some(value) = slot {
            bytes += key.len() + value.len();
        }
    }
    prop_assert_eq!(store.stats().dataset_bytes(), bytes);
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
        let mut slots = Model::default();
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
                    let mut wire = Vec::new();
                    encode(&reply, &mut wire)?;
                    let reference = expected(step, &mut slots);
                    prop_assert_eq!(decode(&wire)?, Some((reference, wire.len())), "step {}", index);
                    if !matches!(step, Step::Set(..) | Step::Del(_)) {
                        prop_assert_eq!(store.stats(), before);
                    }
                    compare(&store, &slots)?;
                    index += 1;
                }
            }
        }
        decoder.finish()?;
        prop_assert_eq!(index, steps.len());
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
}
