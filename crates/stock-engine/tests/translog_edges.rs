//! The translog's edges, from Java's `LocalTranslogTests` and the classes
//! they cover: which syncs report sequence numbers, what closes the
//! translog, buffering, size retention, and the bounds each check allows.
// ARITH: test sequence numbers, offsets and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_stock_engine::seqno::UNASSIGNED_SEQ_NO;
use oss_stock_engine::translog::{
    CHECKPOINT_FILE_NAME, Checkpoint, IndexOp, MemDisk, Operation, Translog, TranslogDisk,
    TranslogError, checkpoint_file_name, generation_file_name, read_global_checkpoint,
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

// persistedSequenceNumberConsumer: every sync reports, the implicit ones too
#[test]
fn sequence_numbers_made_durable_by_a_roll_or_snapshot_are_reported_by_the_next_sync() {
    let (_, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.roll_generation().unwrap();
    t.add(&index(1, 1)).unwrap();
    drop(t.snapshot_all().unwrap());
    t.add(&index(2, 1)).unwrap();
    assert_eq!(t.sync().unwrap(), [0, 1, 2]);
    t.add(&index(3, 1)).unwrap();
    t.deletion_policy()
        .set_local_checkpoint_of_safe_commit(0)
        .unwrap();
    t.trim_unreferenced_readers().unwrap();
    assert_eq!(t.sync().unwrap(), [3]);
}

// Translog.rollGeneration: any exception is tragic
#[test]
fn a_roll_that_fails_halfway_closes_the_translog() {
    let (disk, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.sync().unwrap();
    disk.put(CHECKPOINT_FILE_NAME, b"not a checkpoint");
    assert!(t.roll_generation().unwrap_err().is_corruption());
    assert!(matches!(t.add(&index(1, 1)), Err(TranslogError::Closed)));
    assert!(matches!(
        t.trim_operations(1, 0),
        Err(TranslogError::Closed)
    ));
}

#[test]
fn a_snapshot_still_reads_generations_trimmed_after_it_was_taken() {
    let (disk, mut t) = fresh();
    for seq in 0..4 {
        t.add(&index(seq, 1)).unwrap();
        t.roll_generation().unwrap();
    }
    let mut snap = t.snapshot_all().unwrap();
    t.deletion_policy()
        .set_local_checkpoint_of_safe_commit(3)
        .unwrap();
    t.trim_unreferenced_readers().unwrap();
    assert!(!disk.exists(&generation_file_name(2)).unwrap());
    let mut seen = Vec::new();
    while let Some(op) = snap.next().unwrap() {
        seen.push(op.seq_no());
    }
    assert_eq!(seen, [3, 2, 1, 0]);
}

#[test]
fn reading_the_open_generation_writes_its_buffer_out_without_a_sync() {
    let (disk, mut t) = fresh();
    let at = t.add(&index(0, 1)).unwrap();
    let before = disk.bytes(CHECKPOINT_FILE_NAME).unwrap();
    assert_eq!(t.read(at).unwrap(), Some(index(0, 1)));
    assert_eq!(
        disk.bytes(CHECKPOINT_FILE_NAME).unwrap(),
        before,
        "no checkpoint was written"
    );
    assert!(t.sync_needed());
    assert_eq!(t.sync().unwrap(), [0]);
}

#[test]
fn trimming_above_an_invalid_sequence_number_is_refused() {
    let (_, mut t) = fresh();
    assert!(matches!(
        t.trim_operations(1, -2),
        Err(TranslogError::Refused(_))
    ));
    t.trim_operations(1, -1).unwrap();
    t.add(&index(0, 1)).unwrap();
}

// TranslogConfig.DEFAULT_BUFFER_SIZE: unsynced operations stay in memory
#[test]
fn unsynced_operations_stay_in_the_buffer_until_it_is_full() {
    let disk = MemDisk::new();
    Translog::create_empty(&disk, "u", -1, 1, 1).unwrap();
    let mut t = Translog::open(
        Arc::new(disk.clone()),
        "u",
        1,
        oss_stock_engine::translog::DEFAULT_BUFFER_SIZE,
    )
    .unwrap();
    let header = disk.bytes(&generation_file_name(2)).unwrap().len();
    for seq in 0..20 {
        t.add(&index(seq, 1)).unwrap();
    }
    assert_eq!(disk.bytes(&generation_file_name(2)).unwrap().len(), header);
    t.sync().unwrap();
    assert!(disk.bytes(&generation_file_name(2)).unwrap().len() > header);
}

// DefaultTranslogDeletionPolicy: the open generation counts toward the size
#[test]
fn size_retention_counts_the_open_generation() {
    let (_, mut t) = fresh();
    for seq in 0..3 {
        t.add(&index(seq, 1)).unwrap();
        t.roll_generation().unwrap();
    }
    let policy = t.deletion_policy();
    policy.set_local_checkpoint_of_safe_commit(2).unwrap();
    // Below the open generation's header alone: only it is kept.
    policy.retention_size_in_bytes = 30;
    policy.retention_total_files = 100;
    t.trim_unreferenced_readers().unwrap();
    assert_eq!(t.min_file_generation(), t.current_generation());
}

// Translog.createEmptyTranslog, setPrimaryTerm: the bounds are allowed
#[test]
fn term_zero_and_the_same_term_are_allowed() {
    let disk = MemDisk::new();
    Translog::create_empty(&disk, "u", -1, 0, 1).unwrap();
    let mut t = Translog::open(Arc::new(disk), "u", 0, 1024).unwrap();
    t.set_primary_term(0).unwrap();
    t.add(&index(0, 0)).unwrap();
}

// TranslogReader.closeIntoTrimmedReader: nothing above the max to trim
#[test]
fn trimming_at_the_max_seq_no_changes_nothing() {
    let (disk, mut t) = fresh();
    for seq in 0..4 {
        t.add(&index(seq, 1)).unwrap();
    }
    t.set_primary_term(2).unwrap();
    t.roll_generation().unwrap();
    t.trim_operations(2, 3).unwrap();
    let ckp = Checkpoint::decode("c", &disk.bytes(&checkpoint_file_name(2)).unwrap()).unwrap();
    assert_eq!(ckp.trimmed_above_seq_no, UNASSIGNED_SEQ_NO);
    t.trim_operations(2, 1).unwrap();
    let ckp = Checkpoint::decode("c", &disk.bytes(&checkpoint_file_name(2)).unwrap()).unwrap();
    assert_eq!(ckp.trimmed_above_seq_no, 1);
}

// Translog.newSnapshot(from, to): one seq# is a range; only overlapping
// generations are read
#[test]
fn a_range_snapshot_reads_only_the_generations_it_overlaps() {
    let (_, mut t) = fresh();
    for seq in 0..6 {
        t.add(&index(seq, 1)).unwrap();
        if seq % 2 == 1 {
            t.roll_generation().unwrap();
        }
    }
    let mut snap = t.snapshot(2, 2, false).unwrap();
    assert_eq!(snap.next().unwrap().map(|o| o.seq_no()), Some(2));
    assert_eq!(snap.next().unwrap(), None);
    assert_eq!(snap.total_operations(), 2);
}

// Translog.recoverFromFiles: Checkpoint.equals leaves the minimum
// generation out
#[test]
fn a_commit_checkpoint_differing_only_in_minimum_generation_is_accepted() {
    let (disk, mut t) = fresh();
    t.add(&index(0, 1)).unwrap();
    t.close().unwrap();
    let mut c = Checkpoint::decode("c", &disk.bytes(CHECKPOINT_FILE_NAME).unwrap()).unwrap();
    assert!(c.min_translog_generation < c.generation);
    c.min_translog_generation = c.generation;
    disk.put(&checkpoint_file_name(c.generation), &c.encode());
    Translog::open(Arc::new(disk), "u", 1, 1024).unwrap();
}

#[test]
fn a_checkpoint_longer_than_its_format_is_refused_by_length() {
    let (disk, t) = fresh();
    t.close().unwrap();
    let mut b = disk.bytes(CHECKPOINT_FILE_NAME).unwrap();
    b.push(0);
    disk.put(CHECKPOINT_FILE_NAME, &b);
    let err = read_global_checkpoint(&disk, "u").unwrap_err();
    assert!(err.to_string().contains("checkpoint is 89 bytes"), "{err}");
}
