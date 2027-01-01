//! A stock shard merging its small segments when its schema says how, each
//! merge taken after a refresh, run without the shard and published back,
//! and keeping every segment it flushed when it does not.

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

/// Runs the merge a refresh made due, as the node's merge thread does.
fn merge_if_due(shard: &mut LocalShard<'_>, dir: &dyn lucene_store::Directory) {
    if !shard.merge_due() {
        return;
    }
    if let Some(merge) = shard.take_merge().expect("take") {
        let ran = merge.run(dir);
        shard.publish_merge(ran).expect("publish");
    }
}

fn schema(merging: Option<(MergeSource, Arc<dyn MergeGate>)>) -> Schema {
    Schema {
        takes_merges: merging.is_some(),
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
        merge_if_due(&mut shard, &dir);
    }
    // The last merge's segment is committed and searched.
    shard.refresh().expect("refresh");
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
            merge_if_due(&mut shard, &dir);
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

/// A refresh merges nothing itself; the merge taken after it runs while the
/// shard takes writes and refreshes, and the next refresh commits it.
#[test]
fn writes_and_refreshes_go_on_while_a_taken_merge_runs() {
    let settings = MergeSettings {
        segments_per_tier: 2,
        max_merge_at_once: 10,
        max_merged_segment_bytes: 64 << 20,
    };
    let source: MergeSource = Arc::new(move || settings.clone());
    let gate = Arc::new(Counting::default());
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut shard = LocalShard::create(
        &dir,
        disk as Arc<dyn TranslogDisk>,
        schema(Some((source, Arc::clone(&gate) as Arc<dyn MergeGate>))),
        1,
        Box::new(|| 0),
    )
    .expect("creates");
    let index = |shard: &mut LocalShard<'_>, i: usize| {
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
    };
    for i in 0..4 {
        index(&mut shard, i);
    }
    assert!(shard.merge_due());
    let segments = |shard: &LocalShard<'_>| {
        shard
            .shard()
            .last_reader()
            .expect("read")
            .segment_readers()
            .len()
    };
    assert_eq!(segments(&shard), 4, "a refresh merges nothing itself");
    let merge = shard.take_merge().expect("take").expect("a tier is full");
    assert!(!shard.merge_due(), "one merge at a time");
    assert!(shard.take_merge().expect("take").is_none());
    // While it runs: a new document, an update and a delete, refreshed.
    index(&mut shard, 4);
    index(&mut shard, 0);
    shard
        .delete("d1", None, &Expect::default())
        .expect("deleted");
    shard.refresh().expect("refresh");
    let ran = std::thread::scope(|s| s.spawn(|| merge.run(&dir)).join().unwrap());
    let before = segments(&shard);
    assert!(shard.publish_merge(ran).expect("publish"));
    assert!(shard.merge_uncommitted());
    shard.refresh().expect("refresh");
    assert_eq!(
        segments(&shard),
        before,
        "a refresh leaves the merge uncommitted"
    );
    // The next write commits it before it looks its id up.
    shard
        .index("d5", br#"{"n":5}"#, None, false, &Expect::default())
        .expect("indexed");
    assert!(!shard.merge_uncommitted());
    let after = segments(&shard);
    assert!(
        after < before,
        "the merge is committed: {before} then {after}"
    );
    for i in [0, 2, 3, 4] {
        assert!(
            shard.get(&format!("d{i}"), false).expect("get").is_some(),
            "d{i}"
        );
    }
    assert!(shard.get("d1", false).expect("get").is_none());
    assert_eq!(shard.get("d0", false).expect("get").expect("d0").version, 2);
}

/// A cancelled merge's run is discarded: nothing is published and its
/// files go.
#[test]
fn a_cancelled_merge_is_discarded() {
    let settings = MergeSettings {
        segments_per_tier: 2,
        max_merge_at_once: 10,
        max_merged_segment_bytes: 64 << 20,
    };
    let source: MergeSource = Arc::new(move || settings.clone());
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut shard = LocalShard::create(
        &dir,
        disk as Arc<dyn TranslogDisk>,
        schema(Some((
            source,
            Arc::new(Counting::default()) as Arc<dyn MergeGate>,
        ))),
        1,
        Box::new(|| 0),
    )
    .expect("creates");
    for i in 0..4 {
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
    let before = lucene_store::Directory::list_all(&dir).expect("list");
    let merge = shard.take_merge().expect("take").expect("due");
    shard.cancel_merge();
    let ran = merge.run(&dir);
    assert!(ran.failed(), "a cancelled merge stops at its first write");
    ran.discard(&dir);
    assert_eq!(
        lucene_store::Directory::list_all(&dir).expect("list"),
        before
    );
    assert!(
        shard.take_merge().expect("take").is_some(),
        "the sources merge again"
    );
}

/// Refuses merges until opened.
#[derive(Default)]
struct Shut(std::sync::atomic::AtomicBool);

impl MergeGate for Shut {
    fn try_start(&self, _bytes: u64) -> Option<Box<dyn MergeGuard>> {
        self.0
            .load(Ordering::Relaxed)
            .then(|| Box::new(()) as Box<dyn MergeGuard>)
    }
}

/// A merge the gate refused is not due again until the caller retries it,
/// and is taken then.
#[test]
fn a_merge_the_gate_refused_is_taken_on_retry() {
    let settings = MergeSettings {
        segments_per_tier: 2,
        max_merge_at_once: 10,
        max_merged_segment_bytes: 64 << 20,
    };
    let source: MergeSource = Arc::new(move || settings.clone());
    let gate = Arc::new(Shut::default());
    let (dir, disk) = (ByteBuffersDirectory::new(), Arc::new(MemDisk::new()));
    let mut shard = LocalShard::create(
        &dir,
        disk as Arc<dyn TranslogDisk>,
        schema(Some((source, Arc::clone(&gate) as Arc<dyn MergeGate>))),
        1,
        Box::new(|| 0),
    )
    .expect("creates");
    for i in 0..4 {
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
    assert!(shard.merge_due());
    assert!(
        shard.take_merge().expect("take").is_none(),
        "the gate refuses"
    );
    assert!(!shard.merge_due());
    shard.retry_refused_merge();
    assert!(shard.merge_due(), "a refused merge is due again on retry");
    gate.0.store(true, Ordering::Relaxed);
    let merge = shard
        .take_merge()
        .expect("take")
        .expect("the gate allows it");
    let ran = merge.run(&dir);
    assert!(shard.publish_merge(ran).expect("publish"));
    assert!(shard.merge_due(), "the next merge is due at once");
    assert!(
        shard.take_merge().expect("take").is_none(),
        "the tier is fine"
    );
    shard.retry_refused_merge();
    assert!(!shard.merge_due(), "nothing refused since");
}
