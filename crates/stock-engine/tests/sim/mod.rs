//! What the peer recovery tests share: a primary, the protocol driven by
//! hand in memory, and what it saw.

// ARITH: test sizes, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]
// Each test file uses its own part of these.
#![allow(dead_code)]

use oss_stock_engine::engine::Schema;
use std::collections::BTreeMap;
use std::sync::Arc;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::recovery::{
    RecoverySource, RecoveryTarget, SourceLimits, TargetLease, TargetStart, start_metadata,
    starting_seq_no,
};
use oss_stock_engine::translog::{MemDisk, Operation, TranslogDisk};

pub fn mapping() -> Arc<Mapping> {
    Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"))
}

pub const LIMITS: SourceLimits = SourceLimits {
    chunk_size: 700,
    max_concurrent_file_chunks: 3,
    max_concurrent_operations: 2,
};

/// Indexes `n` documents `prefix0..` on the primary; answers the
/// operations as the translog holds them, for live replication.
pub fn write(shard: &mut LocalShard<'_>, prefix: &str, n: usize) -> Vec<Operation> {
    let mut ops = Vec::new();
    for i in 0..n {
        let source = format!(r#"{{"n":{i},"pad":"{}"}}"#, "x".repeat(40));
        let written = shard
            .index(
                &format!("{prefix}{i}"),
                source.as_bytes(),
                None,
                false,
                &Expect::default(),
            )
            .expect("indexes");
        let mut snapshot = shard
            .translog_snapshot(written.seq_no, written.seq_no)
            .expect("reads");
        ops.push(snapshot.next().expect("reads").expect("logged"));
    }
    ops
}

/// Every live document: id to (seq_no, version, source).
pub fn docs(
    shard: &mut LocalShard<'_>,
    ids: &[String],
) -> BTreeMap<String, Option<(i64, i64, Vec<u8>)>> {
    ids.iter()
        .map(|id| {
            let got = shard
                .get(id, true)
                .expect("reads")
                .map(|f| (f.seq_no, f.version, f.source));
            (id.clone(), got)
        })
        .collect()
}

/// What one run of the protocol saw.
#[derive(Debug, Default)]
pub struct Seen {
    pub chunks: usize,
    pub max_in_flight: usize,
    pub batches: usize,
    pub ops: usize,
    pub seq_no_based: bool,
}

/// Runs a recovery of `primary` (whose files are in `primary_dir`) into a
/// target on `dir` and `disk`; `during` writes on the primary once the
/// target is tracked and answers the operations, which reach the target as
/// live replication. Answers the recovered shard's checkpoints and what the
/// protocol did.
pub fn recover<'t>(
    primary: &mut LocalShard<'_>,
    primary_dir: &dyn Directory,
    dir: &'t ByteBuffersDirectory,
    disk: &Arc<dyn TranslogDisk>,
    during: &mut dyn FnMut(&mut LocalShard<'_>) -> Vec<Operation>,
) -> (LocalShard<'t>, Seen) {
    recover_with(primary, primary_dir, dir, disk, during, LIMITS)
}

pub fn recover_with<'t>(
    primary: &mut LocalShard<'_>,
    primary_dir: &dyn Directory,
    dir: &'t ByteBuffersDirectory,
    disk: &Arc<dyn TranslogDisk>,
    during: &mut dyn FnMut(&mut LocalShard<'_>) -> Vec<Operation>,
    limits: SourceLimits,
) -> (LocalShard<'t>, Seen) {
    let mut seen = Seen::default();
    let start = starting_seq_no(
        dir,
        Arc::clone(disk),
        Schema::new(mapping()),
        1,
        Box::new(|| 0),
        true,
    );
    let (md, start) = start_metadata(dir, disk.as_ref(), start);
    let mut source = RecoverySource::start(
        primary,
        primary_dir,
        TargetStart {
            metadata: &md,
            starting_seq_no: start,
        },
        TargetLease::NotUsed,
        limits,
    )
    .expect("starts");
    seen.seq_no_based = source.is_seq_no_based();
    let mut target = RecoveryTarget::new(
        dir,
        Arc::clone(disk),
        Schema::new(mapping()),
        1,
        Box::new(|| 0),
        "sim",
        1 << 20,
    );
    if source.files_info().is_some() {
        target.files_info().expect("info");
        loop {
            let mut flight = Vec::new();
            while let Some(chunk) = source.next_file_chunk(primary, primary_dir).expect("reads") {
                assert!(chunk.content.len() <= limits.chunk_size);
                flight.push(chunk);
            }
            if flight.is_empty() {
                break;
            }
            assert!(flight.len() <= limits.max_concurrent_file_chunks);
            seen.max_in_flight = seen.max_in_flight.max(flight.len());
            // Chunks in flight may land in any order.
            for chunk in flight.into_iter().rev() {
                target
                    .file_chunk(&chunk.md, chunk.position, chunk.content, chunk.last)
                    .expect("lands");
                source.file_chunk_done();
                seen.chunks += 1;
            }
        }
        assert!(source.files_sent());
        let gcp = primary.seq_no_stats().global_checkpoint;
        target
            .clean_files(source.source_metadata().expect("file based"), gcp)
            .expect("cleans");
    }
    target.prepare_for_translog().expect("opens");
    // Tracking starts: from here every new write reaches the target live.
    let live = during(primary);
    target.index_translog_ops(&live, -1).expect("replicates");
    source.start_phase2(primary).expect("phase 2");
    let later = during(primary);
    target.index_translog_ops(&later, -1).expect("replicates");
    loop {
        let mut flight = Vec::new();
        while let Some(batch) = source.next_ops().expect("reads") {
            let bytes: usize = batch.operations.iter().map(op_bytes).sum();
            let largest = batch.operations.iter().map(op_bytes).max().unwrap_or(0);
            assert!(
                bytes < limits.chunk_size + largest,
                "a batch closes past the chunk size"
            );
            flight.push(batch);
        }
        if flight.is_empty() {
            break;
        }
        assert!(flight.len() <= limits.max_concurrent_operations);
        for batch in flight {
            seen.batches += 1;
            seen.ops += batch.operations.len();
            let lcp = target
                .index_translog_ops(&batch.operations, batch.max_seen_auto_id_timestamp)
                .expect("applies");
            source.ops_done(lcp).expect("covers the range");
        }
    }
    assert!(source.ops_sent());
    let gcp = primary.seq_no_stats().max_seq_no;
    primary.set_global_checkpoint(gcp);
    target
        .finalize(gcp, source.trim_above_seq_no())
        .expect("finalizes");
    source.finish(primary).expect("finishes");
    (target.into_shard().expect("hands over"), seen)
}

pub fn op_bytes(op: &Operation) -> usize {
    match op {
        Operation::Index(i) => 48 + i.id.len() * 2 + i.source.len(),
        Operation::Delete(d) => 48 + d.id.len() * 2,
        Operation::NoOp(n) => 48 + n.reason.len() * 2,
    }
}

pub fn ids(prefixes: &[(&str, usize)]) -> Vec<String> {
    prefixes
        .iter()
        .flat_map(|(p, n)| (0..*n).map(move |i| format!("{p}{i}")))
        .collect()
}

/// A primary with `before` documents in its safe commit and `after` more
/// only in its translog.
pub fn primary_with<'d>(
    dir: &'d ByteBuffersDirectory,
    before: usize,
    after: usize,
) -> LocalShard<'d> {
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    let mut primary =
        LocalShard::create(dir, disk, Schema::new(mapping()), 1, Box::new(|| 0)).expect("creates");
    write(&mut primary, "a", before);
    primary.set_global_checkpoint(i64::try_from(before).expect("small") - 1);
    primary.flush(true).expect("flushes");
    write(&mut primary, "b", after);
    primary
}

pub fn fresh() -> (ByteBuffersDirectory, Arc<dyn TranslogDisk>) {
    (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()))
}

/// Whether `primary` still holds history from `from` for a recovery: a
/// flush at a new global checkpoint trims what nothing holds.
pub fn history_held(primary: &mut LocalShard<'_>, from: i64) -> bool {
    write(primary, "z", 1);
    let max = primary.seq_no_stats().max_seq_no;
    primary.set_global_checkpoint(max);
    primary.flush(true).expect("flushes");
    primary.flush(true).expect("flushes again");
    primary.has_complete_history(from).expect("reads")
}
