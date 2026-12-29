//! Both halves of a peer recovery, a Rust primary and a Rust copy, with the
//! test moving the messages in memory as the node will over transport:
//! file based into an empty copy and into a copy of another history,
//! sequence-number based for a copy behind by operations, writes on the
//! primary while it runs, the limits, and a cancel
//! ([spec](../../../docs/specs/stock-peer-recovery/SPEC.md), AC-6, AC-7).

// ARITH: test sizes, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

mod sim;

use oss_stock_engine::engine::Schema;
use std::sync::Arc;

use lucene_store::{ByteBuffersDirectory, Directory};
use oss_stock_engine::engine::LocalShard;
use oss_stock_engine::recovery::SourceLimits;
use oss_stock_engine::translog::{MemDisk, OpenMode, TranslogDisk};
use sim::*;

#[test]
fn an_empty_copy_recovers_file_based_with_writes_while_operations_are_sent() {
    let (pdir, pdisk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    let mut primary = LocalShard::create(&pdir, pdisk, Schema::new(mapping()), 1, Box::new(|| 0))
        .expect("creates");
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
    let mut primary = LocalShard::create(&pdir, pdisk, Schema::new(mapping()), 1, Box::new(|| 0))
        .expect("creates");
    write(&mut primary, "p", 12);
    primary.set_global_checkpoint(11);
    primary.flush(true).expect("flushes");

    let (dir, disk) = (
        ByteBuffersDirectory::new(),
        Arc::new(MemDisk::new()) as Arc<dyn TranslogDisk>,
    );
    {
        let mut stale = LocalShard::create(
            &dir,
            Arc::clone(&disk),
            Schema::new(mapping()),
            1,
            Box::new(|| 0),
        )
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
    let mut primary = LocalShard::create(&pdir, pdisk, Schema::new(mapping()), 1, Box::new(|| 0))
        .expect("creates");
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
fn the_last_batch_closing_on_the_size_limit_still_finishes() {
    let pdir = ByteBuffersDirectory::new();
    let mut primary = primary_with(&pdir, 4, 5);
    let (dir, disk) = fresh();
    // Every operation passes a one-byte limit: each closes its batch, the
    // last one too, and the end of the snapshot is found by an empty read.
    let one = SourceLimits {
        chunk_size: 1,
        max_concurrent_file_chunks: 1,
        max_concurrent_operations: 1,
    };
    let (mut copy, seen) = recover_with(&mut primary, &pdir, &dir, &disk, &mut |_| Vec::new(), one);
    assert_eq!((seen.batches, seen.ops), (5, 5));
    let all = ids(&[("a", 4), ("b", 5)]);
    assert_eq!(docs(&mut copy, &all), docs(&mut primary, &all));
}

#[test]
fn a_copy_with_nothing_to_replay_still_gets_one_batch() {
    let pdir = ByteBuffersDirectory::new();
    let mut primary = primary_with(&pdir, 6, 0);
    let (dir, disk) = fresh();
    let (_, seen) = recover(&mut primary, &pdir, &dir, &disk, &mut |_| Vec::new());
    assert_eq!(
        (seen.batches, seen.ops),
        (1, 0),
        "an empty batch tells the target the totals"
    );
}

#[test]
fn a_copy_whose_translog_is_damaged_recovers_file_based() {
    let pdir = ByteBuffersDirectory::new();
    let mut primary = primary_with(&pdir, 6, 0);
    let (dir, disk) = fresh();
    drop(recover(&mut primary, &pdir, &dir, &disk, &mut |_| Vec::new()).0);
    let ckp = disk.open("translog.ckp", OpenMode::Write).expect("opens");
    ckp.write_at(0, &[0xff; 16]).expect("damages");
    let (mut copy, seen) = recover(&mut primary, &pdir, &dir, &disk, &mut |_| Vec::new());
    assert!(!seen.seq_no_based, "an unreadable translog asks for files");
    let all = ids(&[("a", 6)]);
    assert_eq!(docs(&mut copy, &all), docs(&mut primary, &all));
}
