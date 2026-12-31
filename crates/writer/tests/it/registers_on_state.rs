//! docs/specs/metadata-on-state/SPEC.md AC-7, AC-10: a shard's commit
//! register (published, and restored from by a takeover), the takeover's head
//! writes and the bucket registers go through a state store when one is
//! given: none reaches the object store, which keeps only the segment data.

use std::sync::Arc;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_store::ByteBuffersDirectory;
use oss_blob::state::{BlobState, MemState, StateStore};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::heads::shard_head_key;
use oss_format::{BucketManifest, CommitManifest, ShardHead, ShardRef};
use oss_writer::bucket::{BucketStore, ManifestWrite};
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::Mapping;
use oss_writer::publish::{OwnRegister, ShardPublisher};
use oss_writer::takeover::{HeadWriters, Settled, commit_checkpoint, restore};

const SHARD: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};

fn split() -> (Arc<Emulator>, Arc<MemState>) {
    (
        Arc::new(Emulator::new(1 << 30, 7)),
        Arc::new(MemState::new(1 << 24)),
    )
}

fn value(state: &MemState, key: &str) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 1 << 20];
    state
        .read(key, &mut buf)
        .unwrap()
        .map(|r| buf[..r.len].to_vec())
}

#[test]
fn a_publish_swaps_the_commit_register_in_state_and_puts_only_segments() {
    let (blob, mem) = split();
    let dir = ByteBuffersDirectory::new();
    let version = LuceneVersion {
        major: 10,
        minor: 4,
        bugfix: 0,
    };
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", version).unwrap();
    w.enable_explicit_documents().unwrap();
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).unwrap();
    let mut shard = Shard::new(&dir, w, mapping, 3, Box::new(|| 0)).unwrap();
    let key = SHARD.manifest_key("").unwrap();
    let mut p = ShardPublisher::new(Arc::clone(&blob) as Arc<dyn BlobStore>, "", &SHARD).unwrap();
    let state: Arc<dyn StateStore> = mem.clone();
    p.commit_register(Arc::new(OwnRegister::in_state(state, key.clone())));
    let mut generations = Vec::new();
    for id in ["a", "b"] {
        shard
            .index(id, br#"{"n":1}"#, false, &Expect::default())
            .unwrap();
        shard.refresh().unwrap();
        let files = shard.committed_files().unwrap();
        let published = p.publish(&dir, &files, 3, "node-1", 0, 1).unwrap();
        generations.push(published.generation);
    }
    assert_eq!(generations[1], generations[0] + 1);
    // Two segment blobs, nothing else: no register PUT and no read.
    assert_eq!(blob.meter().count(S3Op::Put), 2);
    assert_eq!(blob.meter().count(S3Op::Get), 0);
    let mut buf = [0u8; 64];
    assert!(blob.read_register(&key, &mut buf).unwrap().is_none());
    let bytes = value(&mem, &key).unwrap();
    let held = CommitManifest::parse(&bytes).unwrap();
    assert_eq!(held.term, 3);
    // A takeover restores the commit from the same registers, and finds
    // none in the object store's own.
    let into = ByteBuffersDirectory::new();
    let restored = restore(&*mem, &*blob, "", &SHARD, &into, &mut vec![0u8; 4096])
        .unwrap()
        .expect("a commit");
    assert_eq!(restored.term, 3);
    let bucket = BlobState::new(Arc::clone(&blob) as Arc<dyn BlobStore>);
    let none = restore(
        &bucket,
        &*blob,
        "",
        &SHARD,
        &ByteBuffersDirectory::new(),
        &mut vec![0u8; 4096],
    );
    assert!(none.unwrap().is_none());
    // The checkpoint a takeover reads comes from the same registers.
    assert!(
        commit_checkpoint(&*mem, &*blob, "", &SHARD)
            .unwrap()
            .is_some()
    );
    assert!(
        commit_checkpoint(&bucket, &*blob, "", &SHARD)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_takeover_settles_a_head_held_in_state() {
    let (blob, mem) = split();
    let head = ShardHead {
        index: "logs".to_owned(),
        shard: 0,
        term: 2,
        owner_node_id: Some("node-2".to_owned()),
        owner_ephemeral_id: Some("e2".to_owned()),
        lease_expires_at_millis: 1_000_000,
        index_uuid: Some("u1".to_owned()),
        writers: vec!["node-0".to_owned(), "node-1".to_owned()],
        sealed: false,
    };
    let key = shard_head_key("", "logs", 0);
    mem.create(&key, &head.to_bytes().unwrap()).unwrap();
    let heads =
        HeadWriters::new(Arc::clone(&blob) as Arc<dyn BlobStore>, "").with_state(mem.clone());
    let settled = heads.settle(&head, &["node-0".to_owned()]).unwrap();
    assert_eq!(settled, Settled::Cleared);
    let bytes = value(&mem, &key).unwrap();
    let now = ShardHead::parse(&bytes).unwrap();
    assert_eq!(now.writers, ["node-1"]);
    assert_eq!(blob.meter().total(), 0);
}

#[test]
fn bucket_registers_live_in_state() {
    let (blob, mem) = split();
    let buckets = BucketStore::new(
        Arc::clone(&blob) as Arc<dyn BlobStore>,
        "",
        ManifestWrite::Json,
    )
    .with_state(mem.clone());
    let manifest = BucketManifest::empty("b1").unwrap();
    assert!(buckets.create(&manifest).unwrap());
    let read = buckets.read("b1").unwrap().expect("created");
    assert!(buckets.swap(&manifest, read.generation).unwrap().is_some());
    assert!(buckets.swap_open(0, read.generation, 0).unwrap());
    assert!(buckets.read_open(0).unwrap().is_some());
    assert_eq!(blob.meter().total(), 0);
}
