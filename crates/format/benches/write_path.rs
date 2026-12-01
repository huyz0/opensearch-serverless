//! Wall-clock bench of the write path's byte-level work: a record encoded,
//! a window's blob assembled. Run with `cargo bench -p oss-format --bench write_path`.

// ARITH: a bench's loop counters and sizes are small constants it chose itself.
#![allow(clippy::arithmetic_side_effects)]

use std::hint::black_box;
use std::time::Instant;

use oss_format::node_log_format::{decode, encode};
use oss_format::{ShardBatch, ShardKey, WalRecord, slice_records};

/// A log-shaped JSON document of about `size` bytes.
fn document(size: usize) -> String {
    let mut s = String::from("{");
    let mut i = 0;
    while s.len() < size {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!(
            "\"field_{i}\":\"value number {i} of the log line\",\"n_{i}\":{}",
            i * 7919
        ));
        i += 1;
    }
    s.push('}');
    s
}

fn time(name: &str, bytes: usize, iterations: usize, mut f: impl FnMut()) {
    for _ in 0..iterations / 10 + 1 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        f();
    }
    let ns = start.elapsed().as_nanos() as f64 / iterations as f64;
    println!(
        "{name:<34} {ns:>10.0} ns/op {:>8.0} MB/s",
        bytes as f64 / ns * 1000.0
    );
}

fn main() {
    for size in [256usize, 2_048, 32_768] {
        let doc = document(size);
        let n = (200_000_000 / size).max(1000);
        time(&format!("record encode {size}B"), doc.len(), n, || {
            let r = WalRecord::index("doc-1", doc.as_str(), 7, 1, 1);
            black_box(r.encode().unwrap());
        });
    }
    let plain = "x".repeat(2048);
    time("record encode 2048B no escapes", 2048, 100_000, || {
        let r = WalRecord::index("doc-1", plain.as_str(), 7, 1, 1);
        black_box(r.encode().unwrap());
    });

    // One window: 4,000 records of about 2 KiB over 200 shards of 20 indexes.
    let doc = document(2_048);
    let records: Vec<_> = (0..4_000)
        .map(|i| {
            WalRecord::index(format!("doc-{i}"), doc.as_str(), i, 1, 1)
                .encode()
                .unwrap()
        })
        .collect();
    let keys: Vec<ShardKey> = (0..200)
        .map(|i| {
            ShardKey::new(
                format!("uuid-{}", i % 20),
                i / 20,
                Some(format!("index-{}", i % 20)),
            )
        })
        .collect();
    let batches: Vec<ShardBatch<'_>> = keys
        .iter()
        .enumerate()
        .map(|(i, k)| ShardBatch {
            shard: k,
            term: 1,
            records: &records[i * 20..(i + 1) * 20],
        })
        .collect();
    let total: usize = records.iter().map(|r| r.bytes().len()).sum();
    time("log window encode (4k x 2KiB)", total, 300, || {
        black_box(encode("node-a", 1, 9, 0, &batches, &[]).unwrap());
    });
    let blob = encode("node-a", 1, 9, 0, &batches, &[]).unwrap();
    time("log window decode header", blob.bytes.len(), 3_000, || {
        black_box(decode(&blob.bytes).unwrap());
    });
    let body = blob.header.body_offset as usize;
    time(
        "log slice parse (4k records)",
        blob.bytes.len() - body,
        200,
        || {
            for s in &blob.header.slices {
                let from = body + s.offset as usize;
                for r in slice_records(&blob.bytes[from..from + s.length as usize]) {
                    black_box(r.unwrap());
                }
            }
        },
    );
}
