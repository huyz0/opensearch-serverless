//! docs/specs/metadata-on-state/SPEC.md AC-9: point-in-time capture, snapshot
//! capture, snapshot restore and the catalog's commit readers read and land
//! shard commit registers in the store they are given, and leave the object
//! store's registers alone.

use std::sync::Arc;

use oss_blob::state::{MemState, StateStore};
use oss_blob::{BlobStore, ByteRange, Emulator, SliceSource};
use oss_format::{FileLocation, ManifestEntry, RestoreIndex, ShardRef, encode_manifest};
use oss_meta::{
    CaptureError, CopyBuffers, DeleteMode, DescriptorStore, SnapshotRestorer, SnapshotTaker,
};

use crate::descriptors::BASE;
use crate::descriptors::point_in_time::{buf, store_of};
use crate::descriptors::point_in_time_capture::{KEEP_ALIVE, index};

/// The bucket and an empty in-memory register store beside it.
fn stores() -> (Arc<dyn BlobStore>, Arc<dyn StateStore>, DescriptorStore) {
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let d = DescriptorStore::new(Arc::clone(&blob), BASE, DeleteMode::Conditional).unwrap();
    (blob, state, d)
}

/// Shard `shard` of `logs`/`u1` published at `term`, its commit register
/// created in `state` only.
fn publish_in(state: &dyn StateStore, shard: u32, term: u64) -> String {
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard,
    };
    let entries = [ManifestEntry {
        name: "_0.si",
        location: FileLocation::Whole { term_dir: "t=1" }.encode(),
        length: 7,
    }];
    let value = encode_manifest(term, Some("n1"), &entries, -1, -1).unwrap();
    let key = at.manifest_key(BASE).unwrap();
    state.create(&key, &value).unwrap();
    key
}

fn bucket_has(blob: &dyn BlobStore, key: &str) -> bool {
    blob.read_register(key, &mut vec![0u8; 1 << 16])
        .unwrap()
        .is_some()
}

#[test]
fn a_point_in_time_reads_commits_from_its_register_store() {
    let (blob, state, d) = stores();
    index(&d, "logs", "u1", 1);
    let key = publish_in(&*state, 0, 3);
    let (_, on_bucket) = store_of(Arc::clone(&blob));
    assert!(
        on_bucket
            .capture(&d, "logs", KEEP_ALIVE, &mut buf())
            .is_err(),
        "the bucket holds no commit"
    );
    let (_, on_state) = store_of(Arc::clone(&blob));
    let view = on_state
        .with_state(Arc::clone(&state))
        .capture(&d, "logs", KEEP_ALIVE, &mut buf())
        .unwrap();
    let frozen = format!("{view:?}");
    assert!(frozen.contains("_0.si"), "{frozen}");
    assert!(!bucket_has(&*blob, &key));
}

#[test]
fn a_snapshot_capture_reads_commits_from_its_register_store() {
    let (blob, state, d) = stores();
    index(&d, "logs", "u1", 1);
    publish_in(&*state, 0, 4);
    let bucket = SnapshotTaker::new(Arc::clone(&blob), BASE);
    let described = bucket.describe(&d, "logs", &mut buf()).unwrap();
    assert!(matches!(
        bucket.capture_shard(&described, 0, &mut buf()),
        Err(CaptureError::NothingPublished(0))
    ));
    let taker = SnapshotTaker::new(Arc::clone(&blob), BASE).with_state(Arc::clone(&state));
    let shard = taker.capture_shard(&described, 0, &mut buf()).unwrap();
    assert_eq!((shard.shard, shard.term), (0, 4));
    assert_eq!(shard.files, [("_0.si".to_owned(), "t=1".to_owned())]);
}

#[test]
fn the_commit_readers_follow_the_catalogs_register_store() {
    let (blob, state, bucket) = stores();
    publish_in(&*state, 0, 3);
    let read = |d: &DescriptorStore| {
        (
            d.commit_segments("logs", "u1", None, 0, &mut buf())
                .unwrap()
                .is_some(),
            d.commit_bytes("logs", "u1", None, 0, &mut buf()).unwrap(),
        )
    };
    // The object store's registers hold no commit: none, and 0 bytes.
    assert_eq!(read(&bucket), (false, Some(0)));
    let on_state = DescriptorStore::new(Arc::clone(&blob), BASE, DeleteMode::Conditional)
        .unwrap()
        .with_state(Arc::clone(&state));
    assert_eq!(read(&on_state), (true, Some(7)));
}

/// A record whose index `logs` (uuid `U1`) has shard 0: `_0.si` whole in
/// term 3, 10 bytes.
const RECORD: &[u8] = br#"{"repo":"r","name":"s","shallow":true,"start_time_in_millis":1,"end_time_in_millis":2,
  "indices":{"logs":{"uuid":"U1","number_of_shards":1,"mapping":"{\"p\":1}","settings":{"index":{"x":1}},
    "shards":[{"shard":0,"term":3,"files":{"_0.si":"t=3"},"lengths":{"_0.si":10}}]}}}"#;

#[test]
fn a_snapshot_restore_lands_the_commit_in_its_register_store() {
    let (blob, state, d) = stores();
    let from = ShardRef {
        index: "logs",
        uuid: "U1",
        shard: 0,
    };
    let base = from.base_path(BASE).unwrap();
    blob.put(
        &format!("{base}t=3/_0.si"),
        &mut SliceSource::new(b"0123456789"),
        &mut [0u8; 64],
    )
    .unwrap();
    let source = RestoreIndex::find(RECORD, "logs").unwrap().unwrap();
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    SnapshotRestorer::new(Arc::clone(&blob), BASE)
        .with_state(Arc::clone(&state))
        .restore_index(
            &d,
            &source,
            "logs2",
            "U2",
            1_000,
            &mut vec![0u8; 1 << 16],
            &mut CopyBuffers {
                read: &mut read,
                write: &mut write,
            },
        )
        .unwrap();
    let to = ShardRef {
        index: "logs2",
        uuid: "U2",
        shard: 0,
    };
    let key = to.manifest_key(BASE).unwrap();
    assert!(!bucket_has(&*blob, &key), "the bucket got the commit");
    assert!(
        state.read(&key, &mut vec![0u8; 1 << 16]).unwrap().is_some(),
        "the register store has no commit"
    );
    // The copied file is data: it stays in the object store.
    let mut copied = Vec::new();
    blob.get(
        &format!("{}t=1/_0.si", to.base_path(BASE).unwrap()),
        ByteRange::Full,
        &mut [0u8; 64],
        &mut |c: &[u8]| {
            copied.extend_from_slice(c);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(copied, b"0123456789");
}

#[test]
fn deleting_an_index_removes_its_commits_from_the_register_store() {
    use crate::descriptors::alias_mutations::NOW;
    use crate::descriptors::index_lifecycle::{
        NO_PINS, NoHeads, keys, lifecycle, queue, shard_blob,
    };
    let (blob, state, _) = stores();
    let d = DescriptorStore::new(Arc::clone(&blob), BASE, DeleteMode::Conditional)
        .unwrap()
        .with_state(Arc::clone(&state));
    let q = queue(&blob);
    let mut l = lifecycle(&d, &q, &NoHeads, &NO_PINS);
    l.create_index(&oss_format::IndexRecord::new("logs", "u1", 1), NOW)
        .unwrap();
    let commit = publish_in(&*state, 0, 3);
    shard_blob(&*blob, "logs", "u1", 0, "t=1/_0.si");
    let deleted = l.delete_index("logs", None, NOW).unwrap().unwrap();
    assert_eq!(deleted.purged.map(|p| p.failed), Some(0), "{deleted:?}");
    assert!(keys(&*blob, "segments/").is_empty());
    assert!(
        state.read(&commit, &mut buf()).unwrap().is_none(),
        "the commit register is left behind"
    );
}
