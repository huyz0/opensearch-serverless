//! A stock shard changing primary term: a promoted copy filling its
//! gaps, a replica reset to its global checkpoint for a primary promoted
//! elsewhere, and a reset history restored from the translog.

use oss_stock_engine::engine::Schema;
use std::sync::Arc;

use lucene_store::ByteBuffersDirectory;
use oss_doc::mapping::Mapping;
use oss_stock_engine::engine::{LocalShard, Replicated};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

fn mapping() -> Arc<Mapping> {
    Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"))
}

fn create<'d>(dir: &'d ByteBuffersDirectory, disk: &Arc<MemDisk>) -> LocalShard<'d> {
    let disk: Arc<dyn TranslogDisk> = disk.clone();
    LocalShard::create(dir, disk, Schema::new(mapping()), 1, Box::new(|| 0)).expect("creates")
}

fn reopen<'d>(
    dir: &'d ByteBuffersDirectory,
    disk: &Arc<MemDisk>,
    term: i64,
) -> (LocalShard<'d>, u64) {
    let disk: Arc<dyn TranslogDisk> = disk.clone();
    LocalShard::open(dir, disk, Schema::new(mapping()), term, Box::new(|| 0)).expect("opens")
}

fn source(shard: &mut LocalShard<'_>, id: &str) -> Option<String> {
    shard
        .get(id, true)
        .expect("reads")
        .map(|f| String::from_utf8(f.source).expect("utf-8"))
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

#[test]
fn a_replica_reset_for_a_new_primary_drops_what_is_above_its_global_checkpoint() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let index = |id, seq_no, primary_term| Replicated::Index {
        id,
        source: br#"{"n":1}"#,
        routing: None,
        seq_no,
        primary_term,
        version: 1,
        auto_generated_id_timestamp: -1,
    };
    {
        let mut s = create(&dir, &disk);
        for (id, seq_no) in [("a", 0), ("b", 1), ("c", 2), ("d", 3)] {
            s.apply(&index(id, seq_no, 1)).expect("applied");
        }
        s.set_global_checkpoint(1);
        s.sync().expect("syncs");
        s.flush(true).expect("flushes");
    }
    let disk_dyn: Arc<dyn TranslogDisk> = disk.clone();
    let (mut s, replayed) = LocalShard::open_at_global_checkpoint(
        &dir,
        disk_dyn,
        Schema::new(mapping()),
        2,
        Box::new(|| 0),
    )
    .expect("reset");
    assert_eq!(replayed, 2, "the empty commit, then up to the checkpoint");
    let stats = s.seq_no_stats();
    assert_eq!((stats.local_checkpoint, stats.max_seq_no), (1, 1));
    assert_eq!(s.shard().primary_term(), 2);
    assert!(source(&mut s, "b").is_some());
    assert_eq!(source(&mut s, "c"), None, "above the checkpoint is gone");
    // The new primary's resync: its operation 2, then the old term's
    // operations above the checkpoint trimmed.
    s.apply(&index("e", 2, 2)).expect("resync");
    s.trim_operations_of_previous_terms(1).expect("trims");
    s.set_global_checkpoint(2);
    s.sync().expect("syncs");
    drop(s);
    let (mut s, _) = reopen(&dir, &disk, 2);
    let stats = s.seq_no_stats();
    assert_eq!((stats.local_checkpoint, stats.max_seq_no), (2, 2));
    assert!(source(&mut s, "e").is_some());
    assert_eq!(source(&mut s, "c"), None);
    assert_eq!(
        source(&mut s, "d"),
        None,
        "the trimmed operation stays gone"
    );
}

#[test]
fn a_reset_copy_promoted_before_any_resync_restores_its_history_from_the_translog() {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    {
        let mut s = create(&dir, &disk);
        for (id, seq_no) in [("a", 0), ("b", 1), ("c", 2), ("d", 3)] {
            s.apply(&Replicated::Index {
                id,
                source: br#"{"n":1}"#,
                routing: None,
                seq_no,
                primary_term: 1,
                version: 1,
                auto_generated_id_timestamp: -1,
            })
            .expect("applied");
        }
        s.set_global_checkpoint(1);
        s.sync().expect("syncs");
        s.flush(true).expect("flushes");
    }
    let disk_dyn: Arc<dyn TranslogDisk> = disk.clone();
    let (mut s, _) = LocalShard::open_at_global_checkpoint(
        &dir,
        disk_dyn,
        Schema::new(mapping()),
        2,
        Box::new(|| 0),
    )
    .expect("reset");
    assert_eq!(source(&mut s, "d"), None);
    assert_eq!(
        s.restore_local_history_from_translog().expect("restores"),
        2
    );
    let stats = s.seq_no_stats();
    assert_eq!((stats.local_checkpoint, stats.max_seq_no), (3, 3));
    assert!(source(&mut s, "c").is_some());
    assert!(source(&mut s, "d").is_some());
    assert_eq!(s.restore_local_history_from_translog().expect("again"), 0);
}
