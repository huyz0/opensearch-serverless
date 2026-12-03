//! docs/specs/ism AC-19 and AC-24: what the count watch costs in requests.

#![cfg(all(feature = "reader", feature = "writer"))]

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{IndexRecord, ManifestEntry, ShardRef, encode_manifest_with_docs};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::ism_counts::RegisterCounts;
use oss_node::ism_threshold::Counts;
use oss_node::ism_watch::Shapes;
use oss_testkit::budget;

const BUF: usize = 1 << 16;

fn rig(shards: u32) -> (Arc<Emulator>, RegisterCounts) {
    let store = Arc::new(Emulator::new(1 << 24, 4));
    let blobs = Arc::clone(&store) as Arc<dyn BlobStore>;
    let descriptors =
        DescriptorStore::new(Arc::clone(&blobs), "", DeleteMode::Conditional).expect("descriptors");
    descriptors
        .create(
            &IndexRecord::new("logs", "u1", shards),
            1,
            &mut vec![0u8; BUF],
        )
        .expect("index");
    for shard in 0..shards {
        let at = ShardRef {
            index: "logs",
            uuid: "u1",
            shard,
        };
        let files: [ManifestEntry<'_>; 0] = [];
        let value = encode_manifest_with_docs(1, None, &files, -1, -1, None, Some(10)).expect("m");
        store
            .create_register(&at.manifest_key("").expect("key"), &value)
            .expect("registers");
    }
    let counts = RegisterCounts::new(blobs, descriptors, "", BUF);
    (store, counts)
}

fn requests(s: &Emulator) -> u64 {
    S3Op::ALL.iter().map(|op| s.meter().count(*op)).sum()
}

#[test]
fn a_threshold_request_costs_the_descriptor_and_a_register_a_shard_and_a_watch_one_read() {
    let (store, counts) = rig(3);
    let before = requests(&store);
    let seen = counts.verify("logs", "u1").expect("reads").expect("known");
    assert_eq!(seen.total, 30);
    budget::check(
        "ism.threshold.requests",
        requests(&store) - before,
        "the owner verifying a 3-shard index: its descriptor and one register a shard",
    );
    let before = requests(&store);
    assert_eq!(
        counts.shape("logs").expect("reads"),
        Some(("u1".to_owned(), 3))
    );
    budget::check(
        "ism.watch.requests",
        requests(&store) - before,
        "an index entering a count state: its descriptor, once; the repeats read nothing",
    );
    assert_eq!(store.meter().count(S3Op::List), 0);
}
