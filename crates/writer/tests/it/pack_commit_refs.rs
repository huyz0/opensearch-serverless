//! The commit reference source: a pack is named when the latest commit of
//! a shard that has a block in it records a file at the pack, and anything
//! unreadable is an error, never "not named".

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_format::{
    BucketManifest, BucketMember, FileLocation, ManifestEntry, PlannedBlock, ShardRef,
    bucket_manifest_key, descriptor_key, encode_manifest, encode_node_pack, node_pack_key,
};
use oss_writer::pack::{CommitReferences, IndexHolds, PackError, PackId, PackReferences};

const NODE: &str = "node-1";
const EPOCH: u64 = 3;
const ORDINAL: u64 = 5;

fn emulator() -> Arc<Emulator> {
    Arc::new(Emulator::new(1 << 30, 7))
}

fn put(e: &Emulator, key: &str, bytes: &[u8]) {
    e.put(key, &mut SliceSource::new(bytes), &mut [0; 16])
        .expect("put");
}

/// A register: generation zero, then `value`.
fn register(e: &Emulator, key: &str, value: &[u8]) {
    let mut blob = 0u64.to_be_bytes().to_vec();
    blob.extend_from_slice(value);
    put(e, key, &blob);
}

/// A pack with one block for shard 0 of `logs` (uuid `u1`), body omitted.
fn pack(e: &Emulator) {
    let planned = [PlannedBlock {
        index_uuid: "u1",
        index_name: "logs",
        shard: 0,
        name: "_0.seg",
        length: 10,
    }];
    let encoded = encode_node_pack(NODE, EPOCH, ORDINAL, &planned).expect("encode");
    let mut bytes = encoded.bytes;
    bytes.extend_from_slice(&[0; 10]);
    put(
        e,
        &node_pack_key("", NODE, EPOCH, ORDINAL).expect("key"),
        &bytes,
    );
}

fn descriptor(e: &Emulator, uuid: &str, bucket: Option<&str>) {
    let bucket = bucket.map_or(String::new(), |b| format!(",\"bucket\":\"{b}\""));
    let json = format!("{{\"name\":\"logs\",\"uuid\":\"{uuid}\",\"number_of_shards\":1{bucket}}}");
    register(
        e,
        &descriptor_key("", "logs").expect("key"),
        json.as_bytes(),
    );
}

/// A commit with one file in pack `ordinal` of this node's epoch.
fn commit(ordinal: u64) -> Vec<u8> {
    let location = FileLocation::NodePacked {
        node: NODE,
        epoch: EPOCH,
        ordinal,
        offset: 0,
        length: 10,
    };
    encode_manifest(
        1,
        Some(NODE),
        &[ManifestEntry {
            name: "_0.cfs",
            location: location.encode(),
            length: 10,
        }],
        -1,
        -1,
    )
    .expect("manifest")
}

fn shard_register(e: &Emulator, commit: &[u8]) {
    let key = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    register(e, &key, commit);
}

/// Holds the incarnations in its list; fails when `broken`.
#[derive(Default)]
struct Holds {
    held: Vec<(&'static str, &'static str)>,
    broken: bool,
}

impl IndexHolds for Holds {
    fn holds(&self, index: &str, uuid: &str) -> Result<bool, PackError> {
        if self.broken {
            return Err(PackError::Blob(oss_blob::BlobError::Unavailable));
        }
        Ok(self.held.contains(&(index, uuid)))
    }
}

fn source_with(e: &Arc<Emulator>, holds: Holds) -> CommitReferences {
    CommitReferences::new(Arc::clone(e) as Arc<dyn BlobStore>, "", Arc::new(holds)).expect("source")
}

fn source(e: &Arc<Emulator>) -> CommitReferences {
    source_with(e, Holds::default())
}

fn asks(source: &CommitReferences) -> Result<bool, PackError> {
    source.names(&PackId {
        node: NODE,
        epoch: EPOCH,
        ordinal: ORDINAL,
    })
}

#[test]
fn a_commit_that_records_a_file_in_the_pack_names_it() {
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", None);
    shard_register(&e, &commit(ORDINAL));
    assert!(asks(&source(&e)).expect("names"));
}

#[test]
fn a_commit_that_records_another_pack_does_not() {
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", None);
    shard_register(&e, &commit(ORDINAL + 1));
    assert!(!asks(&source(&e)).expect("names"));
}

#[test]
fn a_pack_that_is_gone_is_named_by_nothing() {
    let e = emulator();
    assert!(!asks(&source(&e)).expect("names"));
}

#[test]
fn a_deleted_missing_or_recreated_index_names_nothing() {
    let e = emulator();
    pack(&e);
    shard_register(&e, &commit(ORDINAL));
    // No descriptor at all.
    assert!(!asks(&source(&e)).expect("absent"));
    // A tombstone.
    register(
        &e,
        &descriptor_key("", "logs").expect("key"),
        b"{\"tombstone\":true}",
    );
    assert!(!asks(&source(&e)).expect("tombstone"));
    // The name was reused by an index with another uuid.
    descriptor(&e, "u2", None);
    assert!(!asks(&source(&e)).expect("recreated"));
}

#[test]
fn a_shard_that_never_committed_names_nothing() {
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", None);
    assert!(!asks(&source(&e)).expect("no register"));
}

#[test]
fn a_bucketed_index_is_read_from_its_bucket_manifest() {
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", Some("b1"));
    let member = BucketMember::first("logs", Some(commit(ORDINAL))).expect("member");
    let doc = BucketManifest::empty("b1")
        .expect("empty")
        .with_member("u1", member)
        .expect("member")
        .encode()
        .expect("encode");
    register(&e, &bucket_manifest_key("", "b1").expect("key"), &doc);
    assert!(asks(&source(&e)).expect("names"));

    let member = BucketMember::first("logs", None).expect("member");
    let doc = BucketManifest::empty("b1")
        .expect("empty")
        .with_member("u1", member)
        .expect("member")
        .encode()
        .expect("encode");
    register(&e, &bucket_manifest_key("", "b1").expect("key"), &doc);
    assert!(!asks(&source(&e)).expect("no commit yet"));
}

#[test]
fn what_cannot_be_read_is_an_error_not_an_answer() {
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", None);
    shard_register(&e, b"not a manifest");
    assert!(asks(&source(&e)).is_err());

    let e = emulator();
    put(
        &e,
        &node_pack_key("", NODE, EPOCH, ORDINAL).expect("key"),
        b"garbage that is no pack header",
    );
    assert!(asks(&source(&e)).is_err());

    let e = emulator();
    pack(&e);
    register(&e, &descriptor_key("", "logs").expect("key"), b"{broken");
    assert!(asks(&source(&e)).is_err());
}

/// One pack header range read pair, then per shard a descriptor and a
/// commit register: no LIST.
#[test]
fn a_question_costs_two_reads_of_the_pack_and_two_of_registers() {
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", None);
    shard_register(&e, &commit(ORDINAL));
    let (whole, ranged) = (e.meter().count(S3Op::Get), e.meter().count(S3Op::GetRange));
    assert!(asks(&source(&e)).expect("names"));
    assert_eq!(e.meter().count(S3Op::Get) - whole, 2);
    assert_eq!(e.meter().count(S3Op::GetRange) - ranged, 2);
    assert_eq!(e.meter().count(S3Op::List), 0);
}

/// A point in time or a snapshot of the incarnation holds its packs whole,
/// before any commit is read.
#[test]
fn a_held_incarnation_names_the_pack_without_reading_a_commit() {
    let e = emulator();
    pack(&e);
    let held = Holds {
        held: vec![("logs", "u1")],
        broken: false,
    };
    let (whole, ranged) = (e.meter().count(S3Op::Get), e.meter().count(S3Op::GetRange));
    assert!(asks(&source_with(&e, held)).expect("names"));
    assert_eq!(e.meter().count(S3Op::Get), whole, "no register read");
    assert_eq!(e.meter().count(S3Op::GetRange) - ranged, 2);

    // Another incarnation of the name is not held.
    let other = Holds {
        held: vec![("logs", "u2")],
        broken: false,
    };
    assert!(!asks(&source_with(&e, other)).expect("names"));
}

#[test]
fn a_view_that_cannot_be_read_is_an_error() {
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", None);
    shard_register(&e, &commit(ORDINAL));
    let broken = Holds {
        held: Vec::new(),
        broken: true,
    };
    assert!(asks(&source_with(&e, broken)).is_err());
}

/// docs/specs/metadata-on-state/SPEC.md AC-13: with the catalog and the
/// commits in another register store, the source reads them there, so a
/// pack a commit names is never judged unnamed because the object store's
/// registers hold nothing.
#[test]
fn registers_held_elsewhere_are_read_there() {
    use oss_blob::state::{MemState, StateStore};
    let e = emulator();
    pack(&e);
    let state = Arc::new(MemState::new(1 << 20));
    let json = br#"{"name":"logs","uuid":"u1","number_of_shards":1}"#;
    state
        .create(&descriptor_key("", "logs").expect("key"), json)
        .expect("descriptor");
    let key = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    state.create(&key, &commit(ORDINAL)).expect("commit");
    assert!(
        !asks(&source(&e)).expect("answers"),
        "the bucket holds none"
    );
    let gets = e.meter().count(S3Op::Get);
    let elsewhere = source(&e).with_state(state);
    assert!(asks(&elsewhere).expect("names"));
    assert_eq!(
        e.meter().count(S3Op::Get) - gets,
        0,
        "only the pack's header ranges reach the object store"
    );
}

/// A deployment that moved only its catalog: the descriptor is read from
/// the catalog's store and the commit from the shards', so a live pack is
/// still named when the two are apart.
#[test]
fn a_catalog_and_commits_in_different_stores_are_each_read_in_theirs() {
    use oss_blob::state::{MemState, StateStore};
    let e = emulator();
    pack(&e);
    shard_register(&e, &commit(ORDINAL));
    let catalog = Arc::new(MemState::new(1 << 20));
    let json = br#"{"name":"logs","uuid":"u1","number_of_shards":1}"#;
    let key = descriptor_key("", "logs").expect("key");
    catalog.create(&key, json).expect("descriptor");
    assert!(
        !asks(&source(&e)).expect("answers"),
        "no descriptor in the bucket"
    );
    assert!(asks(&source(&e).with_catalog_state(catalog)).expect("names"));
    // The other way round: the catalog in the bucket, the commits held.
    let e = emulator();
    pack(&e);
    descriptor(&e, "u1", None);
    let shards = Arc::new(MemState::new(1 << 20));
    let commit_key = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    shards
        .create(&commit_key, &commit(ORDINAL))
        .expect("commit");
    assert!(asks(&source(&e).with_shard_state(shards)).expect("names"));
}

#[test]
fn by_shard_registers_a_commit_names_its_pack_with_no_descriptor_until_it_is_removed() {
    let e = emulator();
    pack(&e);
    shard_register(&e, &commit(ORDINAL));
    // No descriptor, or one of another incarnation: the register still names it.
    assert!(asks(&source(&e).by_shard_registers()).expect("no descriptor"));
    descriptor(&e, "u2", None);
    assert!(asks(&source(&e).by_shard_registers()).expect("another uuid's descriptor"));
    // The register removed (a reclaimed index): named by nothing.
    let key = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    e.delete(&key).expect("delete");
    let reads = e.meter().count(S3Op::Get);
    assert!(!asks(&source(&e).by_shard_registers()).expect("removed"));
    assert!(e.meter().count(S3Op::Get) > reads, "the register is read");
}
