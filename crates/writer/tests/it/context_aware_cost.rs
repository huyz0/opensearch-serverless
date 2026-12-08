// ARITH: a hand-run measurement over small constants; an overflow would be a test bug, and debug builds panic on it.
#![allow(clippy::arithmetic_side_effects)]

//! docs/specs/context-aware-segments AC-9: the cost of partitioning a write.
//! Prints the time of 20,000 writes with the setting off, on with one
//! partition, and on with eight partitions in runs of 100. Run with
//! `cargo test -p oss-writer --release --test it context_aware_cost -- --ignored --nocapture`.

use std::time::Instant;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_index::segment_infos;
use lucene_store::ByteBuffersDirectory;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn run(label: &str, aware: bool, partitions: usize) {
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(
        br#"{"properties":{"tenant":{"type":"keyword"},"msg":{"type":"text"},"n":{"type":"integer"}}}"#,
    )
    .expect("mapping");
    let s = Shard::new(&dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
    let mut s = if aware {
        s.with_context_aware(Some("tenant"), 128)
    } else {
        s
    };
    let started = Instant::now();
    for i in 0..20_000usize {
        let tenant = (i / 100) % partitions;
        let source =
            format!(r#"{{"tenant":"t{tenant}","msg":"event number {i} of the run","n":{i}}}"#);
        s.index(
            &format!("d{i}"),
            source.as_bytes(),
            false,
            &Expect::default(),
        )
        .expect("indexed");
    }
    s.refresh().expect("refresh");
    let took = started.elapsed();
    let segments = segment_infos::read_latest(&dir)
        .expect("commit")
        .segments
        .len();
    println!("{label}: {took:?} for 20000 writes, {segments} segments");
}

#[test]
#[ignore = "a measurement, run by hand"]
fn the_cost_of_partitioning_a_write() {
    run("off", false, 1);
    run("on, 1 partition", true, 1);
    run("on, 8 partitions in runs of 100", true, 8);
    run("off (again)", false, 1);
}

/// The process's peak resident memory in KiB, from `/proc/self/status`.
fn peak_kib() -> u64 {
    use std::io::{BufRead, BufReader};
    let Ok(file) = std::fs::File::open("/proc/self/status") else {
        return 0;
    };
    BufReader::new(file)
        .lines()
        .map_while(Result::ok)
        .find_map(|l| l.strip_prefix("VmHWM:").map(str::to_owned))
        .and_then(|v| v.split_whitespace().next().and_then(|n| n.parse().ok()))
        .unwrap_or(0)
}

fn memory(aware: bool, partitions: usize) {
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mapping = Mapping::parse(
        br#"{"properties":{"tenant":{"type":"keyword"},"msg":{"type":"text"},"n":{"type":"integer"}}}"#,
    )
    .expect("mapping");
    let s = Shard::new(&dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
    let mut s = if aware {
        s.with_context_aware(Some("tenant"), 128)
    } else {
        s
    };
    let base = peak_kib();
    for i in 0..60_000usize {
        let tenant = i % partitions;
        let source =
            format!(r#"{{"tenant":"t{tenant}","msg":"event number {i} of the run","n":{i}}}"#);
        s.index(
            &format!("d{i}"),
            source.as_bytes(),
            false,
            &Expect::default(),
        )
        .expect("indexed");
    }
    println!(
        "aware={aware} partitions={partitions}: peak {} KiB, {} KiB over the start",
        peak_kib(),
        peak_kib().saturating_sub(base)
    );
}

#[test]
#[ignore = "a measurement, run by hand in its own process"]
fn memory_off() {
    memory(false, 1);
}

#[test]
#[ignore = "a measurement, run by hand in its own process"]
fn memory_on_one_partition() {
    memory(true, 1);
}

#[test]
#[ignore = "a measurement, run by hand in its own process"]
fn memory_on_sixteen_interleaved_partitions() {
    memory(true, 16);
}
