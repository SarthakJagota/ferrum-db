//! Run with cargo run --release --example fragmented_array.
use std::hint::black_box;
use std::time::{Duration, Instant};

use ferrumdb::protocol::{Frame, IncrementalDecoder, decode};

const CHUNK: usize = 16;
const WARMUPS: usize = 3;
const SAMPLES: usize = 11;
const BATCH: u32 = 5;

fn stateless(input: &[u8]) -> Frame {
    let mut end = 0;
    for chunk in input.chunks(CHUNK) {
        end += chunk.len();
        if let Some((frame, consumed)) = decode(&input[..end]).unwrap() {
            assert_eq!(consumed, input.len());
            return frame;
        }
    }
    panic!("incomplete fixture")
}

fn incremental(input: &[u8]) -> Frame {
    let mut decoder = IncrementalDecoder::new();
    let mut total = 0;
    for chunk in input.chunks(CHUNK) {
        let (used, result) = decoder.feed(chunk).unwrap();
        total += used;
        if let Some(frame) = result {
            assert_eq!(total, input.len());
            return frame;
        }
    }
    panic!("incomplete fixture")
}

fn measure(parse: fn(&[u8]) -> Frame, input: &[u8]) -> Duration {
    let start = Instant::now();
    for _ in 0..BATCH {
        black_box(parse(black_box(input)));
    }
    start.elapsed() / BATCH
}

fn main() {
    println!("elements bytes chunk stateless_us incremental_us speedup");
    for count in [100, 500, 1000, 2000] {
        let mut wire = format!("*{count}\r\n").into_bytes();
        wire.extend_from_slice(&b":1\r\n".repeat(count));
        let expected = Frame::Array((0..count).map(|_| Frame::Integer(1)).collect());
        assert_eq!(stateless(&wire), expected);
        assert_eq!(incremental(&wire), expected);

        let mut baseline = Vec::new();
        let mut streaming = Vec::new();
        for round in 0..WARMUPS + SAMPLES {
            let (a, b) = if round % 2 == 0 {
                (measure(stateless, &wire), measure(incremental, &wire))
            } else {
                let b = measure(incremental, &wire);
                (measure(stateless, &wire), b)
            };
            if round >= WARMUPS {
                baseline.push(a);
                streaming.push(b);
            }
        }
        baseline.sort_unstable();
        streaming.sort_unstable();
        let a = baseline[SAMPLES / 2].as_secs_f64() * 1e6;
        let b = streaming[SAMPLES / 2].as_secs_f64() * 1e6;
        println!("{count} {} {CHUNK} {a:.3} {b:.3} {:.2}x", wire.len(), a / b);
    }
}
