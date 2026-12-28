//! Manual timings of journal encoding without a file. See `server/hot_paths.rs`.
use super::*;
use std::hint::black_box;
use std::time::Instant;

#[test]
#[ignore = "prints timings and asserts no thresholds"]
fn serialization_stages() {
    const BYTES: usize = 4 * 1024 * 1024;
    let key = [b'k'; 24];
    for size in [64, 1024, 4096, 65536] {
        let value = vec![b'x'; size];
        let operations = (BYTES / size).min(20_000);
        let frame = |value: &[u8]| {
            let mut batch = Batch::default();
            batch.push(Effect::Put(&key, value, None));
            batch
        };
        let wire = frame(&value).wire;
        let checksum = || {
            black_box(crc32(black_box(&wire)));
        };
        let whole = || drop(black_box(frame(black_box(&value)).finish().unwrap()));
        let stages: [(&str, &dyn Fn()); 2] = [("crc32", &checksum), ("journal_frame", &whole)];
        for (stage, run) in stages {
            let mut samples: Vec<f64> = (0..9)
                .map(|_| {
                    let began = Instant::now();
                    (0..operations).for_each(|_| run());
                    began.elapsed().as_nanos() as f64 / operations as f64
                })
                .collect();
            samples.sort_by(f64::total_cmp);
            println!(
                "HOT {stage},{size},{:.1},{:.1},{:.1}",
                samples[4], samples[0], samples[8]
            );
        }
    }
}
