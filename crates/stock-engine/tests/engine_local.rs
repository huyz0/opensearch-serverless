//! A stock shard on a local directory, through its public API: writes on a
//! primary and a replica, the translog behind them, commits with Java's
//! user data, and reopening (`recoverFromTranslog`).

use std::sync::Arc;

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
    s.apply(&index(2, 2)).expect("again");
    assert_eq!(
        source(&mut s, "x").as_deref(),
        Some(r#"{"n":1}"#),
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
