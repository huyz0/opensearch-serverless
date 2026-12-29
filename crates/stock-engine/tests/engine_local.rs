//! A stock shard on a local directory, through its public API: writes on a
//! primary and a replica, the translog behind them, commits with Java's
//! user data, and reopening (`recoverFromTranslog`).

#[path = "fault_disk/mod.rs"]
mod fault_disk;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use lucene_store::ByteBuffersDirectory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::{Expect, Refused};
use oss_stock_engine::engine::{EngineError, LocalShard, Replicated};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

fn mapping() -> Arc<Mapping> {
    Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"))
}

fn create<'d>(dir: &'d ByteBuffersDirectory, disk: &Arc<MemDisk>) -> LocalShard<'d> {
    let disk: Arc<dyn TranslogDisk> = disk.clone();
    LocalShard::create(dir, disk, mapping(), 1, Box::new(|| 0)).expect("creates")
}

fn reopen<'d>(
    dir: &'d ByteBuffersDirectory,
    disk: &Arc<MemDisk>,
    term: i64,
) -> (LocalShard<'d>, u64) {
    let disk: Arc<dyn TranslogDisk> = disk.clone();
    LocalShard::open(dir, disk, mapping(), term, Box::new(|| 0)).expect("opens")
}

fn source(shard: &mut LocalShard<'_>, id: &str) -> Option<String> {
    shard
        .get(id, true)
        .expect("reads")
        .map(|f| String::from_utf8(f.source).expect("utf-8"))
}

#[test]
fn a_primary_numbers_writes_and_a_conflict_takes_no_number() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    let a = s
        .index("a", br#"{"n":1}"#, None, false, &Expect::default())
        .expect("a");
    let b = s
        .index("b", br#"{"n":2}"#, None, false, &Expect::default())
        .expect("b");
    assert_eq!((a.seq_no, b.seq_no, a.primary_term), (0, 1, 1));
    let conflict = s.index("a", br#"{"n":3}"#, None, true, &Expect::default());
    assert!(matches!(
        conflict,
        Err(EngineError::Refused(Refused::Conflict(_)))
    ));
    let d = s.delete("a", None, &Expect::default()).expect("deletes");
    assert_eq!((d.seq_no, d.version), (2, 2));
    assert_eq!(s.processed_checkpoint(), 2);
    assert_eq!(
        s.seq_no_stats().local_checkpoint,
        -1,
        "nothing persisted before a sync"
    );
    s.sync().expect("syncs");
    assert_eq!(s.seq_no_stats().local_checkpoint, 2);
    assert_eq!(source(&mut s, "a"), None);
    assert_eq!(source(&mut s, "b").as_deref(), Some(r#"{"n":2}"#));
}

#[test]
fn synced_writes_survive_a_reopen_through_the_translog() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let (translog_uuid, history_uuid) = {
        let mut s = create(&dir, &disk);
        s.index("a", br#"{"n":1}"#, None, false, &Expect::default())
            .expect("a");
        // A primary alone: the global checkpoint follows its own.
        s.set_global_checkpoint(0);
        s.flush(true).expect("flushes");
        s.index("b", br#"{"n":2}"#, Some("r"), false, &Expect::default())
            .expect("b");
        s.delete("a", None, &Expect::default()).expect("delete");
        s.sync().expect("syncs");
        (s.translog_uuid().to_owned(), s.history_uuid().to_owned())
    };
    let (mut s, replayed) = reopen(&dir, &disk, 1);
    assert_eq!(replayed, 2, "only what the commit did not hold");
    assert_eq!(
        (s.translog_uuid(), s.history_uuid()),
        (translog_uuid.as_str(), history_uuid.as_str())
    );
    assert_eq!(s.seq_no_stats().max_seq_no, 2);
    assert_eq!(s.processed_checkpoint(), 2);
    assert_eq!(source(&mut s, "a"), None);
    let b = s.get("b", false).expect("reads").expect("found");
    assert_eq!((b.seq_no, b.routing.as_deref()), (1, Some("r")));
    let c = s
        .index("c", br#"{"n":3}"#, None, false, &Expect::default())
        .expect("c");
    assert_eq!(c.seq_no, 3, "numbering continues after the replay");
}

#[test]
fn a_reopen_after_a_flush_replays_nothing() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    {
        let mut s = create(&dir, &disk);
        s.index("a", br#"{"n":1}"#, None, false, &Expect::default())
            .expect("a");
        // A primary alone: the global checkpoint follows its own.
        s.set_global_checkpoint(0);
        s.flush(true).expect("flushes");
    }
    let (s, replayed) = reopen(&dir, &disk, 1);
    assert_eq!((replayed, s.processed_checkpoint()), (0, 0));
}

#[test]
fn a_replica_keeps_the_primarys_numbers_in_any_order() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    let index = |seq_no, n: i64| Replicated::Index {
        id: if seq_no == 2 { "x" } else { "y" },
        source: if n == 1 { br#"{"n":1}"# } else { br#"{"n":2}"# },
        routing: None,
        seq_no,
        primary_term: 1,
        version: seq_no + 1,
        auto_generated_id_timestamp: -1,
    };
    s.apply(&index(2, 1)).expect("2");
    assert_eq!(
        (s.processed_checkpoint(), s.seq_no_stats().max_seq_no),
        (-1, 2),
        "a gap below"
    );
    s.apply(&index(0, 2)).expect("0");
    s.apply(&Replicated::NoOp {
        seq_no: 1,
        primary_term: 1,
        reason: "filling gaps",
    })
    .expect("1");
    assert_eq!(s.processed_checkpoint(), 2);
    s.apply(&Replicated::Index {
        id: "z",
        source: br#"{"n":3}"#,
        routing: None,
        seq_no: 2,
        primary_term: 1,
        version: 1,
        auto_generated_id_timestamp: -1,
    })
    .expect("again");
    assert_eq!(
        source(&mut s, "z"),
        None,
        "a processed number changes nothing"
    );
    s.apply(&Replicated::Delete {
        id: "y",
        routing: None,
        seq_no: 3,
        primary_term: 1,
        version: 2,
    })
    .expect("3");
    assert_eq!(source(&mut s, "y"), None);
    s.set_global_checkpoint(3);
    s.sync().expect("syncs");
    s.flush(true).expect("flushes");
    drop(s);
    let (s, replayed) = reopen(&dir, &disk, 1);
    assert_eq!(
        (
            replayed,
            s.processed_checkpoint(),
            s.seq_no_stats().max_seq_no
        ),
        (0, 3, 3)
    );
}

#[test]
fn a_promotion_writes_under_the_new_term_and_never_goes_back() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    s.set_primary_term(3).expect("promoted");
    let w = s
        .index("a", br#"{"n":1}"#, None, false, &Expect::default())
        .expect("a");
    assert_eq!(w.primary_term, 3);
    assert!(s.set_primary_term(2).is_err());
}

fn commits(dir: &ByteBuffersDirectory) -> Vec<String> {
    use lucene_store::Directory;
    let mut names: Vec<String> = dir
        .list_all()
        .expect("lists")
        .into_iter()
        .filter(|n| n.starts_with("segments_"))
        .collect();
    names.sort();
    names
}

fn translog_generations(disk: &MemDisk) -> usize {
    disk.names().iter().filter(|n| n.ends_with(".tlog")).count()
}

#[test]
fn commits_and_translog_stay_until_the_global_checkpoint_passes_them() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    s.index("a", br#"{"n":1}"#, None, false, &Expect::default())
        .expect("a");
    s.flush(true).expect("flushes");
    assert_eq!(
        commits(&dir).len(),
        2,
        "the empty commit is still the safe one"
    );
    let generations = translog_generations(&disk);
    s.flush(false).expect("nothing to flush");
    assert_eq!(commits(&dir).len(), 2, "no new operation, no commit");
    s.set_global_checkpoint(0);
    s.index("b", br#"{"n":2}"#, None, false, &Expect::default())
        .expect("b");
    s.flush(false).expect("flushes");
    assert_eq!(
        commits(&dir).len(),
        2,
        "the first flush's commit is safe now"
    );
    assert!(translog_generations(&disk) <= generations + 1);
    s.set_global_checkpoint(1);
    s.flush(true).expect("flushes");
    assert_eq!(commits(&dir).len(), 1, "the newest commit is the safe one");
    assert_eq!(
        translog_generations(&disk),
        1,
        "the translog keeps only the open generation"
    );
    drop(s);
    let (s, replayed) = reopen(&dir, &disk, 1);
    assert_eq!((replayed, s.seq_no_stats().max_seq_no), (0, 1));
}

/// Every operation the committed Lucene index holds, soft-deleted or not,
/// by sequence number.
fn held(dir: &ByteBuffersDirectory) -> Vec<i64> {
    let mut seq_nos = Vec::new();
    oss_shard_engine::seq_nos_above(dir, -1, |s| seq_nos.push(s)).expect("reads");
    seq_nos.sort_unstable();
    seq_nos
}

#[test]
fn a_stale_replicated_operation_is_kept_as_history_only() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    s.apply(&Replicated::Delete {
        id: "y",
        routing: None,
        seq_no: 1,
        primary_term: 1,
        version: 2,
    })
    .expect("1");
    s.apply(&Replicated::Index {
        id: "y",
        source: br#"{"n":1}"#,
        routing: None,
        seq_no: 0,
        primary_term: 1,
        version: 1,
        auto_generated_id_timestamp: -1,
    })
    .expect("0, older than the delete");
    s.apply(&Replicated::Index {
        id: "x",
        source: br#"{"n":2}"#,
        routing: None,
        seq_no: 3,
        primary_term: 1,
        version: 2,
        auto_generated_id_timestamp: -1,
    })
    .expect("3");
    s.apply(&Replicated::Delete {
        id: "x",
        routing: None,
        seq_no: 2,
        primary_term: 1,
        version: 1,
    })
    .expect("2, older than the index");
    assert_eq!(source(&mut s, "y"), None);
    assert_eq!(source(&mut s, "x").as_deref(), Some(r#"{"n":2}"#));
    assert_eq!(
        held(&dir),
        [0, 1, 2, 3],
        "every operation is in the history once"
    );
}

#[test]
fn an_operation_of_a_newer_term_waits_for_the_promotion() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    let op = Replicated::NoOp {
        seq_no: 0,
        primary_term: 2,
        reason: "r",
    };
    assert!(matches!(
        s.apply(&op),
        Err(EngineError::TermAhead {
            operation: 2,
            shard: 1
        })
    ));
    assert_eq!(s.seq_no_stats().max_seq_no, -1, "nothing changed");
    s.set_primary_term(2).expect("promoted");
    s.apply(&op).expect("applies");
    assert_eq!(s.processed_checkpoint(), 0);
}

#[test]
fn a_flush_after_a_refresh_still_rolls_and_trims_the_translog() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    s.index("a", br#"{"n":1}"#, None, false, &Expect::default())
        .expect("a");
    s.set_global_checkpoint(0);
    s.refresh().expect("refreshes");
    let before = translog_generations(&disk);
    s.flush(false).expect("flushes");
    assert_eq!(
        translog_generations(&disk),
        1,
        "rolled and trimmed to the open generation (was {before})"
    );
    assert_eq!(commits(&dir).len(), 1);
}

#[test]
fn a_commit_above_the_persisted_global_checkpoint_is_rolled_back_on_open() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    {
        let mut s = create(&dir, &disk);
        s.index("a", br#"{"n":1}"#, None, false, &Expect::default())
            .expect("a");
        s.index("b", br#"{"n":2}"#, None, false, &Expect::default())
            .expect("b");
        // No global checkpoint: the flush's commit is not safe.
        s.flush(true).expect("flushes");
        assert_eq!(commits(&dir).len(), 2);
    }
    let (mut s, replayed) = reopen(&dir, &disk, 1);
    assert_eq!(replayed, 2, "back to the empty commit, then the translog");
    assert_eq!(source(&mut s, "b").as_deref(), Some(r#"{"n":2}"#));
    assert_eq!(held(&dir), [0, 1], "each operation once");
}

#[test]
fn what_lucene_holds_above_the_commits_checkpoint_counts_as_processed() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    {
        let mut s = create(&dir, &disk);
        let index = |id, seq_no| Replicated::Index {
            id,
            source: br#"{"n":1}"#,
            routing: None,
            seq_no,
            primary_term: 1,
            version: 1,
            auto_generated_id_timestamp: -1,
        };
        s.apply(&index("a", 0)).expect("0");
        s.apply(&index("c", 3)).expect("3");
        s.apply(&Replicated::Delete {
            id: "c",
            routing: None,
            seq_no: 2,
            primary_term: 1,
            version: 1,
        })
        .expect("2, stale: kept as history");
        s.apply(&Replicated::NoOp {
            seq_no: 4,
            primary_term: 1,
            reason: "r",
        })
        .expect("4");
        // The commit holds 0, 2, 3 and 4, local checkpoint 0. A global
        // checkpoint past the gap at 1 makes it the safe commit.
        s.set_global_checkpoint(4);
        s.sync().expect("syncs");
        s.refresh().expect("commits");
    }
    let (mut s, replayed) = reopen(&dir, &disk, 1);
    assert_eq!(replayed, 0, "2, 3 and 4 are in Lucene already");
    assert_eq!(s.processed_checkpoint(), 0);
    s.apply(&Replicated::NoOp {
        seq_no: 1,
        primary_term: 1,
        reason: "gap",
    })
    .expect("fills");
    assert_eq!(s.processed_checkpoint(), 4);
    s.refresh().expect("commits");
    assert_eq!(
        held(&dir),
        [0, 1, 2, 3, 4],
        "the stale delete and the no-op not written twice"
    );
}

#[test]
fn a_translog_failure_after_lucene_took_the_write_fails_the_shard() {
    let (dir, mem) = (ByteBuffersDirectory::new(), MemDisk::new());
    let disk = fault_disk::FaultDisk {
        inner: mem.clone(),
        writes_left: Arc::new(AtomicUsize::new(usize::MAX)),
    };
    let shared: Arc<dyn TranslogDisk> = Arc::new(disk.clone());
    let mut s = LocalShard::create(&dir, shared, mapping(), 1, Box::new(|| 0)).expect("creates");
    s.index("a", br#"{"n":1}"#, None, false, &Expect::default())
        .expect("a");
    s.sync().expect("syncs");
    disk.writes_left.store(0, Ordering::SeqCst);
    // The write fills the translog's buffer only; the sync fails.
    s.index("b", br#"{"n":2}"#, None, false, &Expect::default())
        .expect("b is buffered");
    assert!(matches!(s.sync(), Err(EngineError::Translog(_))));
    assert!(s.failure().is_some());
    disk.writes_left.store(usize::MAX, Ordering::SeqCst);
    assert!(matches!(
        s.index("c", br#"{"n":3}"#, None, false, &Expect::default()),
        Err(EngineError::Failed(_))
    ));
    assert!(matches!(s.refresh(), Err(EngineError::Failed(_))));
    assert!(matches!(s.get("a", true), Err(EngineError::Failed(_))));
}

#[test]
fn a_promoted_copy_fills_the_numbers_its_old_primary_gave_out() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut s = create(&dir, &disk);
    for seq_no in [0, 3] {
        s.apply(&Replicated::NoOp {
            seq_no,
            primary_term: 1,
            reason: "r",
        })
        .expect("applied");
    }
    assert_eq!(s.processed_checkpoint(), 0);
    s.set_primary_term(2).expect("promoted");
    assert_eq!(s.fill_seq_no_gaps(2).expect("filled"), 2);
    let stats = s.seq_no_stats();
    assert_eq!((stats.local_checkpoint, stats.max_seq_no), (3, 3));
    assert_eq!(s.fill_seq_no_gaps(2).expect("nothing left"), 0);
    let mut ops = s.translog_snapshot(1, 2).expect("snapshot");
    let mut terms = Vec::new();
    while let Some(op) = ops.next().expect("next") {
        terms.push((op.seq_no(), op.primary_term()));
    }
    terms.sort_unstable();
    assert_eq!(
        terms,
        [(1, 2), (2, 2)],
        "the gaps are no-ops of the new term"
    );
}
