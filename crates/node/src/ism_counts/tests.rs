use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{
    IndexRecord, ManifestEntry, ShardRef, encode_manifest, encode_manifest_with_docs,
};
use oss_meta::{DeleteMode, DescriptorStore};

use super::RegisterCounts;
use crate::ism_threshold::Counts;

const BUF: usize = 1 << 16;

struct Rig {
    store: Arc<Emulator>,
    counts: RegisterCounts,
}

fn rig(shards: u32) -> Rig {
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
    let counts = RegisterCounts::new(descriptors, "", BUF);
    Rig { store, counts }
}

fn publish(r: &Rig, shard: u32, docs: Option<u64>) {
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard,
    };
    let files: [ManifestEntry<'_>; 0] = [];
    let value = match docs {
        Some(n) => encode_manifest_with_docs(1, None, &files, -1, -1, None, Some(n)),
        None => encode_manifest(1, None, &files, -1, -1),
    }
    .expect("encodes");
    let key = at.manifest_key("").expect("key");
    r.store.create_register(&key, &value).expect("registers");
}

#[test]
fn the_count_is_the_sum_of_the_shards_manifests_at_one_read_each() {
    let r = rig(3);
    for (shard, docs) in [(0, 10), (1, 20), (2, 5)] {
        publish(&r, shard, Some(docs));
    }
    let before = r.store.meter().count(S3Op::Get);
    let seen = r.counts.verify("logs", "u1").unwrap().expect("known");
    assert_eq!((seen.total, seen.shards), (35, 3));
    // the descriptor, then a register a shard; no LIST
    assert_eq!(r.store.meter().count(S3Op::Get) - before, 1 + 3);
    assert_eq!(r.store.meter().count(S3Op::List), 0);
}

#[test]
fn a_shard_that_does_not_say_or_has_no_commit_makes_the_count_unknown() {
    let r = rig(2);
    publish(&r, 0, Some(10));
    assert!(
        r.counts.verify("logs", "u1").unwrap().is_none(),
        "no commit yet"
    );
    publish(&r, 1, None);
    assert!(
        r.counts.verify("logs", "u1").unwrap().is_none(),
        "no docs key"
    );
}

#[test]
fn another_uuid_or_a_missing_index_is_unknown() {
    let r = rig(1);
    publish(&r, 0, Some(7));
    assert!(r.counts.verify("logs", "other").unwrap().is_none());
    assert!(r.counts.verify("absent", "u1").unwrap().is_none());
}

/// docs/specs/metadata-on-state/SPEC.md AC-18: with the catalog in another
/// register store, the count reads the descriptor and the commits there.
#[test]
fn the_count_reads_the_catalogs_register_store() {
    use oss_blob::state::{MemState, StateStore};
    let store = Arc::new(Emulator::new(1 << 24, 4));
    let state = Arc::new(MemState::new(1 << 20));
    let descriptors = DescriptorStore::new(
        Arc::clone(&store) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Conditional,
    )
    .expect("descriptors")
    .with_state(Arc::clone(&state) as Arc<dyn StateStore>);
    descriptors
        .create(&IndexRecord::new("logs", "u1", 1), 1, &mut vec![0u8; BUF])
        .expect("index");
    let files: [ManifestEntry<'_>; 0] = [];
    let value = encode_manifest_with_docs(1, None, &files, -1, -1, None, Some(7)).expect("m");
    let key = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    state.create(&key, &value).expect("commit");
    let counts = RegisterCounts::new(descriptors, "", BUF);
    let seen = counts.verify("logs", "u1").unwrap().expect("known");
    assert_eq!(seen.total, 7);
    assert_eq!(store.meter().total(), 0);
}
