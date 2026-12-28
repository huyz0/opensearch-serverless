//! Both halves of a peer recovery, a Rust primary and a Rust copy, with the
//! test moving the messages in memory as the node will over transport:
//! file based into an empty copy and into a copy of another history,
//! sequence-number based for a copy behind by operations, writes on the
//! primary while it runs, the limits, and a cancel
//! ([spec](../../../docs/specs/stock-peer-recovery/SPEC.md), AC-6, AC-7).

// ARITH: test sizes, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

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

fn mapping() -> Arc<Mapping> {
    Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"))
}

const LIMITS: SourceLimits = SourceLimits {
    chunk_size: 700,
    max_concurrent_file_chunks: 3,
    max_concurrent_operations: 2,
};

/// Indexes `n` documents `prefix0..` on the primary; answers the
/// operations as the translog holds them, for live replication.
fn write(shard: &mut LocalShard<'_>, prefix: &str, n: usize) -> Vec<Operation> {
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
fn docs(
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
struct Seen {
    chunks: usize,
    max_in_flight: usize,
    batches: usize,
    ops: usize,
    seq_no_based: bool,
}

/// Runs a recovery of `primary` (whose files are in `primary_dir`) into a
/// target on `dir` and `disk`; `during` writes on the primary once the
/// target is tracked and answers the operations, which reach the target as
/// live replication. Answers the recovered shard's checkpoints and what the
/// protocol did.
fn recover<'t>(
    primary: &mut LocalShard<'_>,
    primary_dir: &dyn Directory,
    dir: &'t ByteBuffersDirectory,
    disk: &Arc<dyn TranslogDisk>,
    during: &mut dyn FnMut(&mut LocalShard<'_>) -> Vec<Operation>,
) -> (LocalShard<'t>, Seen) {
    let mut seen = Seen::default();
    let start = starting_seq_no(dir, Arc::clone(disk), mapping(), 1, Box::new(|| 0), true);
    let (md, start) = start_metadata(dir, disk.as_ref(), start);
    let mut source = RecoverySource::start(
        primary,
        primary_dir,
        TargetStart {
            metadata: &md,
            starting_seq_no: start,
        },
        TargetLease::NotUsed,
        LIMITS,
    )
    .expect("starts");
    seen.seq_no_based = source.is_seq_no_based();
    let mut target = RecoveryTarget::new(
        dir,
        Arc::clone(disk),
        mapping(),
        1,
        Box::new(|| 0),
        "sim",
        1 << 20,
    );
    if source.files_info().is_some() {
        target.files_info().expect("info");
        loop {
            let mut flight = Vec::new();
            while let Some(chunk) = source.next_file_chunk(primary_dir).expect("reads") {
                assert!(chunk.content.len() <= LIMITS.chunk_size);
                flight.push(chunk);
            }
            if flight.is_empty() {
                break;
            }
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
                bytes < LIMITS.chunk_size + largest,
                "a batch closes past the chunk size"
            );
            flight.push(batch);
        }
        if flight.is_empty() {
            break;
        }
        assert!(flight.len() <= LIMITS.max_concurrent_operations);
        for batch in flight {
            seen.batches += 1;
            seen.ops += batch.operations.len();
            let lcp = target
                .index_translog_ops(&batch.operations, batch.max_seen_auto_id_timestamp)
                .expect("applies");
            source.ops_done(lcp);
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

fn op_bytes(op: &Operation) -> usize {
    match op {
        Operation::Index(i) => 48 + i.id.len() * 2 + i.source.len(),
        Operation::Delete(d) => 48 + d.id.len() * 2,
        Operation::NoOp(n) => 48 + n.reason.len() * 2,
    }
}

fn ids(prefixes: &[(&str, usize)]) -> Vec<String> {
    prefixes
        .iter()
        .flat_map(|(p, n)| (0..*n).map(move |i| format!("{p}{i}")))
        .collect()
}

#[test]
fn an_empty_copy_recovers_file_based_with_writes_while_operations_are_sent() {
    let (pdir, pdisk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    let mut primary =
        LocalShard::create(&pdir, pdisk, mapping(), 1, Box::new(|| 0)).expect("creates");
    write(&mut primary, "c", 30);
    primary.set_global_checkpoint(29);
    primary
        .flush(true)
        .expect("flushes: the safe commit holds 0..=29");
    write(&mut primary, "t", 10);

    let (dir, disk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    let mut round = 0;
    let (mut copy, seen) = recover(&mut primary, &pdir, &dir, &disk, &mut |p| {
        round += 1;
        write(p, &format!("l{round}-"), 3)
    });
    assert!(!seen.seq_no_based);
    assert!(seen.chunks > 0 && seen.max_in_flight <= LIMITS.max_concurrent_file_chunks);
    assert_eq!(
        seen.max_in_flight, LIMITS.max_concurrent_file_chunks,
        "the window fills"
    );
    assert_eq!(
        seen.ops, 13,
        "30..=39 and the three written before the operation step"
    );
    assert!(seen.batches > 1, "batches close at the chunk size");
    let all = ids(&[("c", 30), ("t", 10), ("l1-", 3), ("l2-", 3)]);
    assert_eq!(docs(&mut copy, &all), docs(&mut primary, &all));
    let max = primary.seq_no_stats().max_seq_no;
    assert_eq!(copy.seq_no_stats().local_checkpoint, max);
    assert!(
        dir.list_all()
            .expect("lists")
            .iter()
            .all(|n| !n.starts_with("recovery."))
    );
}

#[test]
fn a_copy_of_another_history_is_replaced() {
    let (pdir, pdisk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    let mut primary =
        LocalShard::create(&pdir, pdisk, mapping(), 1, Box::new(|| 0)).expect("creates");
    write(&mut primary, "p", 12);
    primary.set_global_checkpoint(11);
    primary.flush(true).expect("flushes");

    let (dir, disk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    {
        let mut stale = LocalShard::create(&dir, Arc::clone(&disk), mapping(), 1, Box::new(|| 0))
            .expect("creates");
        write(&mut stale, "stale", 5);
        stale.set_global_checkpoint(4);
        stale.flush(true).expect("flushes");
    }
    let (mut copy, seen) = recover(&mut primary, &pdir, &dir, &disk, &mut |_| Vec::new());
    assert!(
        !seen.seq_no_based,
        "another history is never sequence based"
    );
    let all = ids(&[("p", 12), ("stale", 5)]);
    assert_eq!(docs(&mut copy, &all), docs(&mut primary, &all));
    assert!(copy.get("stale0", true).expect("reads").is_none());
    assert_eq!(copy.history_uuid(), primary.history_uuid());
}

#[test]
fn a_copy_behind_by_operations_recovers_without_files() {
    let (pdir, pdisk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    let mut primary =
        LocalShard::create(&pdir, pdisk, mapping(), 1, Box::new(|| 0)).expect("creates");
    write(&mut primary, "a", 8);
    primary.set_global_checkpoint(7);
    primary.flush(true).expect("flushes");
    let (dir, disk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    drop(recover(&mut primary, &pdir, &dir, &disk, &mut |_| Vec::new()).0);
    // The copy goes away; the primary writes on without flushing past it.
    write(&mut primary, "b", 6);
    let (mut copy, seen) = recover(&mut primary, &pdir, &dir, &disk, &mut |p| write(p, "c", 1));
    assert!(
        seen.seq_no_based,
        "the translog holds every operation from the copy's start"
    );
    assert_eq!(seen.chunks, 0);
    assert_eq!(
        seen.ops, 7,
        "b0..b5 and the first c0 written before the operation step"
    );
    let all = ids(&[("a", 8), ("b", 6), ("c", 1)]);
    assert_eq!(docs(&mut copy, &all), docs(&mut primary, &all));
    assert_eq!(
        copy.seq_no_stats().local_checkpoint,
        primary.seq_no_stats().max_seq_no
    );
}

#[test]
fn a_cancel_gives_back_the_commit_and_the_history() {
    let (pdir, pdisk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    let mut primary =
        LocalShard::create(&pdir, pdisk, mapping(), 1, Box::new(|| 0)).expect("creates");
    write(&mut primary, "a", 20);
    primary.set_global_checkpoint(19);
    primary.flush(true).expect("flushes");
    let empty = Default::default();
    let mut source = RecoverySource::start(
        &mut primary,
        &pdir,
        TargetStart {
            metadata: &empty,
            starting_seq_no: -2,
        },
        TargetLease::NotUsed,
        LIMITS,
    )
    .expect("starts");
    let held: Vec<String> = source.files_info().expect("file based").names.clone();
    let dir = ByteBuffersDirectory::new();
    let disk: Arc<dyn TranslogDisk> = Arc::new(MemDisk::new());
    {
        let mut target =
            RecoveryTarget::new(&dir, disk, mapping(), 1, Box::new(|| 0), "c", 1 << 20);
        let chunk = source
            .next_file_chunk(&pdir)
            .expect("reads")
            .expect("a chunk");
        target
            .file_chunk(&chunk.md, chunk.position, chunk.content, chunk.last)
            .expect("lands");
        // The primary moves on: a new safe commit, and the held one stays.
        write(&mut primary, "b", 20);
        primary.set_global_checkpoint(39);
        primary.flush(true).expect("flushes");
        primary.flush(true).expect("flushes again");
        let files = pdir.list_all().expect("lists");
        assert!(
            held.iter().all(|f| files.contains(f)),
            "the held commit's files stay"
        );
        // The history from 20 on is held too.
        assert!(primary.has_complete_history(20).expect("reads"));
    }
    assert!(
        dir.list_all().expect("lists").is_empty(),
        "the target left nothing"
    );
    source.cancel(&mut primary);
    write(&mut primary, "c", 1);
    primary.set_global_checkpoint(40);
    primary.flush(true).expect("flushes");
    let files = pdir.list_all().expect("lists");
    assert!(
        held.iter().any(|f| !files.contains(f)),
        "released, the old commit goes"
    );
    assert!(
        !primary.has_complete_history(20).expect("reads"),
        "released, the history is trimmed"
    );
}
