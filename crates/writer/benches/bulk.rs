//! Wall-clock bench of the bulk body read. Run with
//! `cargo bench -p oss-writer --bench bulk`.

// ARITH: a bench's loop counters and sizes are small constants it chose itself.
#![allow(clippy::arithmetic_side_effects)]

use std::hint::black_box;
use std::time::Instant;

use oss_writer::bulk::{BodyReader, Defaults};

fn body(docs: usize, doc_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..docs {
        out.extend_from_slice(
            format!("{{\"index\":{{\"_index\":\"logs-2026\",\"_id\":\"doc-{i}\"}}}}\n").as_bytes(),
        );
        let mut s = String::from("{");
        let mut f = 0;
        while s.len() < doc_bytes {
            if f > 0 {
                s.push(',');
            }
            s.push_str(&format!(
                "\"field_{f}\":\"value {f} of the log line\",\"n_{f}\":{}",
                f * 7919
            ));
            f += 1;
        }
        s.push_str("}\n");
        out.extend_from_slice(s.as_bytes());
    }
    out
}

fn main() {
    let defaults = Defaults::default();
    for (docs, size) in [(5_000usize, 256usize), (2_000, 2_048), (100, 65_536)] {
        let body = body(docs, size);
        let iterations = 200_000_000 / body.len() + 3;
        let run = || {
            let mut reader = BodyReader::new(&defaults);
            for chunk in body.chunks(16 * 1024) {
                reader.feed(chunk).unwrap();
                black_box(reader.take());
            }
            reader.finish().unwrap();
        };
        run();
        let start = Instant::now();
        for _ in 0..iterations {
            run();
        }
        let ns = start.elapsed().as_nanos() as f64 / iterations as f64;
        println!(
            "bulk read {docs} x {size}B: {:>9.0} ns/doc {:>7.0} MB/s",
            ns / docs as f64,
            body.len() as f64 / ns * 1000.0
        );
    }
}
