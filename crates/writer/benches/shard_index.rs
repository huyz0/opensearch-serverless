//! Wall-clock bench of indexing documents into a shard, then a refresh.
//! Run with `cargo bench -p oss-writer --bench shard_index`.

// ARITH: a bench's loop counters and sizes are small constants it chose itself.
#![allow(clippy::arithmetic_side_effects)]

use std::hint::black_box;
use std::time::Instant;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn doc(i: usize) -> String {
    format!(
        "{{\"@timestamp\":\"2026-12-01T10:{:02}:{:02}Z\",\"level\":\"{}\",\"host\":\"web-{}\",\
         \"message\":\"GET /api/v1/items/{i} returned {} in {} ms for user {}\",\
         \"status\":{},\"bytes\":{},\"took\":{}.5,\"tags\":[\"a\",\"b\"]}}",
        (i / 60) % 60,
        i % 60,
        ["INFO", "WARN", "ERROR"][i % 3],
        i % 40,
        [200, 404, 500][i % 3],
        i % 900,
        i % 5000,
        [200, 404, 500][i % 3],
        i * 13 % 100_000,
        i % 700
    )
}

fn run(name: &str, mapping: &[u8], docs: usize, rounds: usize) {
    let sources: Vec<String> = (0..docs).map(doc).collect();
    let bytes: usize = sources.iter().map(String::len).sum();
    let mut best = f64::MAX;
    for _ in 0..rounds {
        let dir = ByteBuffersDirectory::new();
        let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
        w.enable_explicit_documents().expect("explicit");
        let mut shard = Shard::new(
            &dir,
            w,
            Mapping::parse(mapping).expect("mapping"),
            1,
            Box::new(|| 0),
        )
        .expect("shard");
        let start = Instant::now();
        for (i, s) in sources.iter().enumerate() {
            black_box(
                shard
                    .index(&format!("id-{i}"), s.as_bytes(), false, &Expect::default())
                    .expect("indexed"),
            );
        }
        let indexed = start.elapsed();
        shard.refresh().expect("refresh");
        let total = start.elapsed();
        best = best.min(total.as_secs_f64());
        println!(
            "  {name}: index {:>6.0} ns/doc, refresh {:>6.0} ns/doc",
            indexed.as_nanos() as f64 / docs as f64,
            (total - indexed).as_nanos() as f64 / docs as f64
        );
    }
    println!(
        "{name}: {docs} docs best {:.0} docs/s {:.1} MB/s",
        docs as f64 / best,
        bytes as f64 / best / 1e6
    );
}

fn main() {
    // `BENCH_DOCS` shrinks the run, for a profiler.
    let docs = std::env::var("BENCH_DOCS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000);
    let rounds = if docs < 20_000 { 1 } else { 3 };
    run("dynamic mapping", br#"{"properties":{}}"#, docs, rounds);
    run(
        "explicit mapping",
        br#"{"properties":{"@timestamp":{"type":"date"},"level":{"type":"keyword"},"host":{"type":"keyword"},"message":{"type":"text"},"status":{"type":"integer"},"bytes":{"type":"long"},"took":{"type":"float"},"tags":{"type":"keyword"}}}"#,
        docs,
        rounds,
    );
}
