//! The translog's rules, from Java's `LocalTranslogTests`: what open
//! recovers or refuses, what add, roll, trim and snapshot do.
// ARITH: test sequence numbers, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_stock_engine::seqno::UNASSIGNED_SEQ_NO;
use oss_stock_engine::translog::{
    CHECKPOINT_FILE_NAME, Checkpoint, DeleteOp, FsDisk, IndexOp, Location, MemDisk, NoOp,
    Operation, Translog, TranslogDisk, TranslogError, checkpoint_file_name, generation_file_name,
    read_global_checkpoint, read_min_translog_generation,
};

fn index(seq_no: i64, term: i64) -> Operation {
    Operation::Index(IndexOp {
        id: format!("d{seq_no}"),
        source: b"{}".to_vec(),
        routing: None,
        version: 1,
        auto_generated_id_timestamp: -1,
        seq_no,
        primary_term: term,
    })
}

fn fresh() -> (MemDisk, Translog) {
    let disk = MemDisk::new();
    Translog::create_empty(&disk, "u", -1, 1, 1).unwrap();
    let t = Translog::open(Arc::new(disk.clone()), "u", 1, 1024).unwrap();
    (disk, t)
}

fn seq_nos(t: &mut Translog, from: i64, to: i64) -> Vec<i64> {
    let mut snap = t.snapshot(from, to, false).unwrap();
    let mut out = Vec::new();
    while let Some(op) = snap.next().unwrap() {
        out.push(op.seq_no());
    }
    out
}

// testSimpleOperations, testReadLocation
#[test]
fn added_operations_read_back_by_snapshot_and_location() {
    let (_, mut t) = fresh();
    let a = t.add(&index(0, 1)).unwrap();
    let d = Operation::Delete(DeleteOp {
        id: "d0".into(),
        routing: Some("r".into()),
        version: 2,
        seq_no: 1,
        primary_term: 1,
    });
    let b = t.add(&d).unwrap();
    assert_eq!(a.generation, 2);
    assert_eq!(b.offset, a.offset + a.size);
    assert_eq!(seq_nos(&mut t, 0, i64::MAX), [0, 1]);
    assert_eq!(t.read(b).unwrap(), Some(d));
    t.roll_generation().unwrap();
    assert_eq!(t.read(a).unwrap(), Some(index(0, 1)));
    assert_eq!(
        t.read(Location {
            generation: 99,
            offset: 0,
            size: 0
        })
        .unwrap(),
        None
    );
}

// testSyncUpTo, persisted sequence numbers
#[test]
fn sync_reports_the_sequence_numbers_it_made_durable_once() {
    let (_, mut t) = fresh();
    assert!(!t.sync_needed());
    t.add(&index(0, 1)).unwrap();
    t.add(&index(1, 1)).unwrap();
    assert!(t.sync_needed());
    assert_eq!(t.sync().unwrap(), [0, 1]);
    assert!(t.sync().unwrap().is_empty());
    t.set_global_checkpoint(1);
    assert!(t.sync_needed());
    assert!(t.sync().unwrap().is_empty());
    assert!(!t.sync_needed());
}

// testSnapshotFromMinGen, testSnapshotWithSeqNoRange, testMissingHistory
#[test]
fn a_ranged_snapshot_filters_and_can_require_every_sequence_number() {
    let (_, mut t) = fresh();
    for seq in [0, 1, 2, 4, 5] {
        t.add(&index(seq, 1)).unwrap();
        if seq == 2 {
            t.roll_generation().unwrap();
        }
    }
    assert_eq!(seq_nos(&mut t, 1, 4), [4, 1, 2]);
    let mut snap = t.snapshot(1, 4, false).unwrap();
    while snap.next().unwrap().is_some() {}
    assert_eq!((snap.total_operations(), snap.skipped_operations()), (5, 2));
    let mut full = t.snapshot(0, 5, true).unwrap();
    let err = loop {
        match full.next() {
            Ok(Some(_)) => {}
            Ok(None) => panic!("seq# 3 is missing"),
            Err(e) => break e,
        }
    };
    assert!(
        matches!(
            err,
            TranslogError::MissingHistory {
                from_seq_no: 0,
                to_seq_no: 5
            }
        ),
        "{err}"
    );
    let mut ok = t.snapshot(4, 5, true).unwrap();
    while ok.next().unwrap().is_some() {}
    assert!(t.snapshot(-1, 3, false).is_err());
    assert!(t.snapshot(3, 2, false).is_err());
    assert!(format!("{full:?}").contains("Snapshot"));
}

// testTrimOperations: older terms only, never the open generation
#[test]
fn trim_operations_drops_older_terms_above_the_sequence_number() {
    let (disk, mut t) = fresh();
    for seq in 0..6 {
        t.add(&index(seq, 1)).unwrap();
    }
    t.set_primary_term(2).unwrap();
    t.roll_generation().unwrap();
    assert!(matches!(
        t.trim_operations(3, 2),
        Err(TranslogError::Refused(_))
    ));
    t.trim_operations(2, 2).unwrap();
    // Trimming again, higher, changes nothing; lower trims further.
    t.trim_operations(2, 4).unwrap();
    let ckp = Checkpoint::decode("c", &disk.bytes(&checkpoint_file_name(2)).unwrap()).unwrap();
    assert_eq!(ckp.trimmed_above_seq_no, 2);
    t.add(&index(3, 2)).unwrap();
    assert_eq!(seq_nos(&mut t, 0, i64::MAX), [3, 0, 1, 2]);
    t.trim_operations(2, 0).unwrap();
    assert_eq!(seq_nos(&mut t, 0, i64::MAX), [3, 0]);
    assert!(t.set_primary_term(1).is_err());
}

// testTranslogOpsCountIsCorrect / roll: an empty generation of the same term is not rolled
#[test]
fn rolling_an_empty_generation_of_the_same_term_does_nothing() {
    let (_, mut t) = fresh();
    t.roll_generation().unwrap();
    assert_eq!(t.current_generation(), 2);
    t.set_primary_term(3).unwrap();
    t.roll_generation().unwrap();
    assert_eq!(t.current_generation(), 3);
    assert!(matches!(
        t.add(&index(0, 4)),
        Err(TranslogError::Refused(_))
    ));
    t.add(&index(0, 3)).unwrap();
    let unassigned = Operation::NoOp(NoOp {
        seq_no: UNASSIGNED_SEQ_NO,
        primary_term: 3,
        reason: "r".into(),
    });
    assert!(matches!(t.add(&unassigned), Err(TranslogError::Refused(_))));
}

// testRecoveryUncommitted, testOpenForeignTranslog, testCheckpointOnDiskFull-ish
#[test]
fn reopening_recovers_every_generation_and_refuses_another_translog() {
    let (disk, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.roll_generation().unwrap();
    t.add(&index(1, 1)).unwrap();
    t.set_global_checkpoint(0);
    t.close().unwrap();
    assert_eq!(read_global_checkpoint(&disk, "u").unwrap(), 0);
    assert_eq!(read_min_translog_generation(&disk, "u").unwrap(), 1);
    assert!(read_global_checkpoint(&disk, "other").is_err());
    let mut again = Translog::open(Arc::new(disk.clone()), "u", 1, 1024).unwrap();
    assert_eq!(again.translog_uuid(), "u");
    assert_eq!(again.current_generation(), 4);
    assert_eq!(again.min_file_generation(), 1);
    assert_eq!(seq_nos(&mut again, 0, i64::MAX), [1, 0]);
    drop(again);
    assert!(
        Translog::open(Arc::new(disk.clone()), "other", 1, 1024)
            .unwrap_err()
            .is_corruption()
    );
    assert!(matches!(
        Translog::open(Arc::new(disk.clone()), "u", 0, 1024),
        Err(TranslogError::Refused(_))
    ));
}

#[test]
fn a_missing_generation_or_checkpoint_is_refused() {
    let (disk, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.roll_generation().unwrap();
    t.close().unwrap();
    let gone = MemDisk::new();
    for name in disk
        .names()
        .into_iter()
        .filter(|n| *n != generation_file_name(2))
    {
        gone.put(&name, &disk.bytes(&name).unwrap());
    }
    let err = Translog::open(Arc::new(gone), "u", 1, 1024).unwrap_err();
    assert!(err.to_string().contains("must be consecutive"), "{err}");
    let no_ckp = MemDisk::new();
    assert!(
        Translog::open(Arc::new(no_ckp.clone()), "u", 1, 1024)
            .unwrap_err()
            .is_corruption()
    );
    no_ckp.put(CHECKPOINT_FILE_NAME, &[0; 200]);
    assert!(
        Translog::open(Arc::new(no_ckp), "u", 1, 1024)
            .unwrap_err()
            .is_corruption()
    );
}

// testRecoverWithUnbackedNextGen / testRecoverWithUnbackedNextGenAndFutureFile
#[test]
fn a_next_generation_never_baked_into_the_checkpoint_is_deleted() {
    let (disk, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.close().unwrap();
    // A roll that copied translog.ckp to translog-2.ckp and created
    // translog-3.tlog, then crashed before translog.ckp named generation 3.
    disk.put(
        &checkpoint_file_name(2),
        &disk.bytes(CHECKPOINT_FILE_NAME).unwrap(),
    );
    disk.put(&generation_file_name(3), b"half a header");
    let mut again = Translog::open(Arc::new(disk.clone()), "u", 1, 1024).unwrap();
    assert_eq!(seq_nos(&mut again, 0, i64::MAX), [0]);
    again.close().unwrap();
    // Without the commit checkpoint the stray file is not deleted, and the
    // new generation cannot be created over it, as in Java.
    disk.put(&generation_file_name(4), b"half a header");
    assert!(matches!(
        Translog::open(Arc::new(disk.clone()), "u", 1, 1024),
        Err(TranslogError::Io(_))
    ));
    disk.put(
        &checkpoint_file_name(3),
        &disk.bytes(CHECKPOINT_FILE_NAME).unwrap(),
    );
    let mut third = Translog::open(Arc::new(disk.clone()), "u", 1, 1024).unwrap();
    assert_eq!(third.current_generation(), 4);
    assert_eq!(seq_nos(&mut third, 0, i64::MAX), [0]);
}

#[test]
fn a_commit_checkpoint_that_disagrees_is_refused() {
    let (disk, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.close().unwrap();
    let wrong = Checkpoint::empty(59, 2, -1, 1);
    disk.put(&checkpoint_file_name(2), &wrong.encode());
    let err = Translog::open(Arc::new(disk), "u", 1, 1024).unwrap_err();
    assert!(
        err.to_string()
            .contains("already exists but has corrupted content"),
        "{err}"
    );
}

#[test]
fn an_operation_newer_than_its_generation_term_is_corruption() {
    let (disk, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.close().unwrap();
    // Append an operation of term 2 to the open generation, whose header
    // says term 1, and move the checkpoint past it.
    let bytes = disk.bytes(&generation_file_name(2)).unwrap();
    let mut frame = Vec::new();
    index(1, 2).write_frame(&mut frame).unwrap();
    let mut patched = bytes.clone();
    patched.extend_from_slice(&frame);
    disk.put(&generation_file_name(2), &patched);
    let mut ckp = Checkpoint::decode("c", &disk.bytes(CHECKPOINT_FILE_NAME).unwrap()).unwrap();
    ckp.offset += i64::try_from(frame.len()).unwrap();
    ckp.num_ops += 1;
    ckp.max_seq_no = 1;
    disk.put(CHECKPOINT_FILE_NAME, &ckp.encode());
    let mut again = Translog::open(Arc::new(disk), "u", 2, 1024).unwrap();
    let mut snap = again.snapshot_all().unwrap();
    let err = loop {
        match snap.next() {
            Ok(Some(_)) => {}
            Ok(None) => panic!("the newer term was read"),
            Err(e) => break e,
        }
    };
    assert!(
        err.to_string().contains("newer than translog header term"),
        "{err}"
    );
}

#[test]
fn create_empty_refuses_an_existing_translog_or_bad_arguments() {
    let (disk, _t) = fresh();
    assert!(matches!(
        Translog::create_empty(&disk, "u", -1, 1, 1),
        Err(TranslogError::Io(_))
    ));
    assert!(matches!(
        Translog::create_empty(&MemDisk::new(), "", -1, 1, 1),
        Err(TranslogError::Refused(_))
    ));
    assert!(matches!(
        Translog::create_empty(&MemDisk::new(), "u", -1, -1, 1),
        Err(TranslogError::Refused(_))
    ));
}

#[test]
fn trim_unreferenced_readers_keeps_what_the_safe_commit_needs() {
    let (disk, mut t) = fresh();
    for seq in 0..9 {
        t.add(&index(seq, 1)).unwrap();
        if seq % 3 == 2 {
            t.roll_generation().unwrap();
        }
    }
    assert_eq!(t.min_file_generation(), 1);
    t.trim_unreferenced_readers().unwrap();
    // Nothing is in a safe commit yet: generation 1 (empty) holds no
    // operation and goes, the rest stay.
    assert_eq!(t.min_file_generation(), 2);
    assert_eq!(t.min_generation_for_seq_no(4), 3);
    t.deletion_policy()
        .set_local_checkpoint_of_safe_commit(4)
        .unwrap();
    t.trim_unreferenced_readers().unwrap();
    assert_eq!(t.min_file_generation(), 3);
    assert!(!disk.exists(&generation_file_name(2)).unwrap());
    assert!(!disk.exists(&checkpoint_file_name(2)).unwrap());
    t.trim_unreferenced_readers().unwrap();
    assert_eq!(seq_nos(&mut t, 0, i64::MAX), [6, 7, 8, 3, 4, 5]);
    assert_eq!(read_min_translog_generation(&disk, "u").unwrap(), 3);
}

#[test]
fn a_full_buffer_is_written_out_unsynced_and_the_file_disk_works_end_to_end() {
    let tmp = oss_testkit::TempDir::new("stock-engine-translog");
    let disk = FsDisk::new(tmp.path()).unwrap();
    Translog::create_empty(&disk, "u", -1, 1, 1).unwrap();
    let mut t = Translog::open(Arc::new(disk.clone()), "u", 1, 64).unwrap();
    for seq in 0..20 {
        t.add(&index(seq, 1)).unwrap();
    }
    let unsynced = std::fs::metadata(tmp.path().join(generation_file_name(2)))
        .unwrap()
        .len();
    assert!(
        unsynced > 59,
        "a full buffer reaches the file before a sync"
    );
    t.roll_generation().unwrap();
    t.close().unwrap();
    let mut again = Translog::open(Arc::new(disk), "u", 1, 64).unwrap();
    assert_eq!(
        seq_nos(&mut again, 0, i64::MAX),
        (0..20).collect::<Vec<_>>()
    );
    assert!(format!("{again:?}").contains("Translog"));
}
