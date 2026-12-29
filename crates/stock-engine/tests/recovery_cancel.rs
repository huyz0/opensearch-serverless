//! A peer recovery cancelled at each step gives back the commit and the
//! translog history the primary held for it, and the copy keeps no
//! temporary file ([spec](../../../docs/specs/stock-peer-recovery/SPEC.md), AC-7).

// ARITH: test sizes, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

mod sim;

use oss_stock_engine::engine::Schema;
use std::sync::Arc;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::recovery::{
    RecoverySource, RecoveryTarget, TargetLease, TargetStart, start_metadata, starting_seq_no,
};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};
use sim::*;

#[test]
fn a_cancel_gives_back_the_commit_and_the_history() {
    let (pdir, pdisk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    let mut primary = LocalShard::create(&pdir, pdisk, Schema::new(mapping()), 1, Box::new(|| 0))
        .expect("creates");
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
        let mut target = RecoveryTarget::new(
            &dir,
            disk,
            Schema::new(mapping()),
            1,
            Box::new(|| 0),
            "c",
            1 << 20,
        );
        let chunk = source
            .next_file_chunk(&mut primary, &pdir)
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

#[test]
fn a_cancel_at_any_step_gives_back_what_was_held() {
    for step in ["start", "files", "cleaned", "operations"] {
        let pdir = ByteBuffersDirectory::new();
        let mut primary = primary_with(&pdir, 6, 6);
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
        let (dir, disk) = fresh();
        {
            let mut target = RecoveryTarget::new(
                &dir,
                disk,
                Schema::new(mapping()),
                1,
                Box::new(|| 0),
                "c",
                1 << 20,
            );
            if step != "start" {
                target.files_info().expect("info");
                while let Some(chunk) = source.next_file_chunk(&mut primary, &pdir).expect("reads")
                {
                    target
                        .file_chunk(&chunk.md, chunk.position, chunk.content, chunk.last)
                        .expect("lands");
                    source.file_chunk_done();
                }
            }
            if step == "cleaned" || step == "operations" {
                target
                    .clean_files(source.source_metadata().expect("files"), 5)
                    .expect("cleans");
                target.prepare_for_translog().expect("opens");
            }
            if step == "operations" {
                source.start_phase2(&mut primary).expect("starts");
                let batch = source.next_ops().expect("reads").expect("a batch");
                target
                    .index_translog_ops(&batch.operations, -1)
                    .expect("applies");
            }
        }
        assert!(
            dir.list_all()
                .expect("lists")
                .iter()
                .all(|n| !n.starts_with("recovery.")),
            "{step}: no temporary file"
        );
        assert!(
            history_held(&mut primary, 6),
            "{step}: held before the cancel"
        );
        source.cancel(&mut primary);
        assert!(
            !history_held(&mut primary, 6),
            "{step}: released by the cancel"
        );
    }
}

#[test]
fn a_cancelled_sequence_number_based_start_gives_back_its_history() {
    let pdir = ByteBuffersDirectory::new();
    let mut primary = primary_with(&pdir, 6, 0);
    let (dir, disk) = fresh();
    drop(recover(&mut primary, &pdir, &dir, &disk, &mut |_| Vec::new()).0);
    write(&mut primary, "b", 4);
    let start = starting_seq_no(
        &dir,
        Arc::clone(&disk),
        Schema::new(mapping()),
        1,
        Box::new(|| 0),
        true,
    );
    let (md, start) = start_metadata(&dir, disk.as_ref(), start);
    let source = RecoverySource::start(
        &mut primary,
        &pdir,
        TargetStart {
            metadata: &md,
            starting_seq_no: start,
        },
        TargetLease::NotUsed,
        LIMITS,
    )
    .expect("starts");
    assert!(source.is_seq_no_based());
    assert!(history_held(&mut primary, start), "held");
    source.cancel(&mut primary);
    assert!(!history_held(&mut primary, start), "released");
}
