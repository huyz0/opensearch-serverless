//! A stock shard merging its small segments after a refresh when its schema
//! says how, and keeping every segment it flushed when it does not.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lucene_store::ByteBuffersDirectory;
use oss_doc::mapping::Mapping;
use oss_shard_engine::{Expect, MergeGate, MergeGuard, MergeSettings, MergeSource};
use oss_stock_engine::engine::{LocalShard, Schema};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};

/// Grants every merge and counts them.
#[derive(Default)]
struct Counting(AtomicU64);

impl MergeGate for Counting {
    fn try_start(&self, _bytes: u64) -> Option<Box<dyn MergeGuard>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Some(Box::new(()))
    }
}

const REFRESHES: usize = 24;

fn schema(merging: Option<(MergeSource, Arc<dyn MergeGate>)>) -> Schema {
    Schema {
        merging,
        ..Schema::new(Arc::new(
            Mapping::from_stock(Some(r#"{"properties":{"n":{"type":"long"}}}"#), true)
                .expect("mapping"),
        ))
    }
}

/// The segments of the last commit after one document and a refresh,
/// `REFRESHES` times, and whether every document is still found by id.
fn segments_after_refreshes(schema: Schema) -> usize {
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut shard = LocalShard::create(
        &dir,
        disk as Arc<dyn TranslogDisk>,
        schema,
        1,
        Box::new(|| 0),
    )
    .expect("creates");
    for i in 0..REFRESHES {
        let body = format!(r#"{{"n":{i}}}"#);
        shard
            .index(
                &format!("d{i}"),
                body.as_bytes(),
                None,
                false,
                &Expect::default(),
            )
            .expect("indexed");
        shard.refresh().expect("refresh");
    }
    for i in 0..REFRESHES {
        assert!(
            shard.get(&format!("d{i}"), false).expect("get").is_some(),
            "d{i} found after the merges"
        );
    }
    shard
        .shard()
        .last_reader()
        .expect("refreshed")
        .segment_readers()
        .len()
}

#[test]
fn a_shard_without_merging_keeps_a_segment_a_refresh() {
    assert_eq!(segments_after_refreshes(schema(None)), REFRESHES);
}

#[test]
fn a_shard_merging_keeps_its_segments_near_a_tier_and_finds_every_document() {
    let gate = Arc::new(Counting::default());
    let settings = MergeSettings {
        segments_per_tier: 4,
        max_merge_at_once: 4,
        max_merged_segment_bytes: 64 << 20,
    };
    let source: MergeSource = Arc::new(move || settings.clone());
    let kept = segments_after_refreshes(schema(Some((
        source,
        Arc::clone(&gate) as Arc<dyn MergeGate>,
    ))));
    assert!(kept <= 8, "{kept} segments after {REFRESHES} refreshes");
    assert!(gate.0.load(Ordering::Relaxed) > 0, "the gate was asked");
}

/// A copy that merged opens again at its global checkpoint, below the
/// newest commit or at it, and holds exactly the operations up to it: the
/// merges' commits roll back with the refreshes' they followed.
#[test]
fn a_copy_that_merged_reopens_at_its_global_checkpoint_with_exactly_its_operations() {
    let settings = MergeSettings {
        segments_per_tier: 4,
        max_merge_at_once: 4,
        max_merged_segment_bytes: 64 << 20,
    };
    let merging = || -> Schema {
        let settings = settings.clone();
        let source: MergeSource = Arc::new(move || settings.clone());
        schema(Some((
            source,
            Arc::new(Counting::default()) as Arc<dyn MergeGate>,
        )))
    };
    let last = i64::try_from(REFRESHES).unwrap();
    for global in [11, last] {
        let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
        let as_disk = || -> Arc<dyn TranslogDisk> { disk.clone() };
        let mut shard =
            LocalShard::create(&dir, as_disk(), merging(), 1, Box::new(|| 0)).expect("creates");
        for i in 0..REFRESHES {
            let body = format!(r#"{{"n":{i}}}"#);
            shard
                .index(
                    &format!("d{i}"),
                    body.as_bytes(),
                    None,
                    false,
                    &Expect::default(),
                )
                .expect("indexed");
            shard.refresh().expect("refresh");
        }
        // Sequence number REFRESHES: d0 again.
        shard
            .index("d0", br#"{"n":-1}"#, None, false, &Expect::default())
            .expect("updated");
        shard.refresh().expect("refresh");
        shard.set_global_checkpoint(global);
        shard.sync().expect("syncs");
        drop(shard);
        let (mut shard, _) =
            LocalShard::open_at_global_checkpoint(&dir, as_disk(), merging(), 1, Box::new(|| 0))
                .expect("reopens");
        shard.refresh().expect("refresh");
        for i in 0..REFRESHES {
            let seq_no = i64::try_from(i).unwrap();
            let found = shard.get(&format!("d{i}"), false).expect("get");
            assert_eq!(found.is_some(), seq_no <= global, "d{i} at {global}");
        }
        let d0 = shard.get("d0", false).expect("get").expect("d0");
        assert_eq!(
            d0.version,
            if global >= last { 2 } else { 1 },
            "at {global}"
        );
    }
}
