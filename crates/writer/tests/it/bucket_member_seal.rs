//! docs/specs/serverless-clusters/SPEC.md AC-30: a bucket member's seal for
//! a move, set in its bucket's manifest and fenced inside the commit swap,
//! over the in-process emulator with its request meter.

// ARITH: test sizes and request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::BTreeMap;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{
    BucketManifest, BucketMember, ManifestCodec, ManifestEntry, bucket_manifest_key,
    encode_manifest,
};
use oss_writer::bucket::{
    BucketCommits, BucketError, BucketStore, ManifestWrite, MemberOutcome, MemberRegister, Swap,
};
use oss_writer::publish::{CommitRegister, PublishError};

const BUCKET: &str = "bk-1";

fn commit(term: u64) -> Vec<u8> {
    let files = [ManifestEntry {
        name: "segments_1",
        location: format!("t={term}"),
        length: 10,
    }];
    encode_manifest(term, Some("nodeA"), &files, 3, -1).unwrap()
}

fn setup() -> (Arc<Emulator>, Arc<dyn BlobStore>) {
    let e = Arc::new(Emulator::new(1 << 30, 7));
    let store = Arc::clone(&e) as Arc<dyn BlobStore>;
    let mut manifest = BucketManifest::empty(BUCKET).unwrap().at_term(4).unwrap();
    for (uuid, name) in [("m1", "one"), ("m2", "two")] {
        let member = BucketMember::first(name, Some(commit(1))).unwrap();
        manifest = manifest.with_member(uuid, member).unwrap();
    }
    let bucket = BucketStore::new(Arc::clone(&store), "", ManifestWrite::Json);
    assert!(bucket.create(&manifest).unwrap());
    (e, store)
}

fn commits(store: &Arc<dyn BlobStore>) -> Arc<BucketCommits> {
    Arc::new(BucketCommits::new(BucketStore::new(
        Arc::clone(store),
        "",
        ManifestWrite::Auto(ManifestCodec::Zstd),
    )))
}

fn stored(store: &Arc<dyn BlobStore>) -> Vec<u8> {
    let key = bucket_manifest_key("", BUCKET).unwrap();
    let mut buf = vec![0u8; 1 << 20];
    let read = store.read_register(&key, &mut buf).unwrap().unwrap();
    buf.truncate(read.len);
    buf
}

fn member(store: &Arc<dyn BlobStore>, uuid: &str) -> BucketMember {
    let bucket = BucketStore::new(Arc::clone(store), "", ManifestWrite::Json);
    let read = bucket.read(BUCKET).unwrap().unwrap();
    read.manifest.member(uuid).unwrap().clone()
}

fn swap(uuid: &str, version: u64, term: u64) -> BTreeMap<String, Swap> {
    BTreeMap::from([(uuid.to_owned(), Swap::new(version, commit(term)))])
}

// AC-30
#[test]
fn a_seal_is_one_read_and_one_swap_and_a_second_only_reads() {
    let (e, store) = setup();
    let commits = commits(&store);
    let (gets, puts) = (e.meter().count(S3Op::Get), e.meter().count(S3Op::Put));
    commits.seal(BUCKET, "m1", true).unwrap();
    assert_eq!(e.meter().count(S3Op::Get) - gets, 1);
    assert_eq!(e.meter().count(S3Op::Put) - puts, 1);
    let m1 = member(&store, "m1");
    assert!(m1.sealed);
    assert_eq!(m1.version, 1, "a seal lands no commit");
    let (gets, puts) = (e.meter().count(S3Op::Get), e.meter().count(S3Op::Put));
    commits.seal(BUCKET, "m1", true).unwrap();
    assert_eq!(
        e.meter().count(S3Op::Get) - gets,
        1,
        "a seal always reads afresh"
    );
    assert_eq!(e.meter().count(S3Op::Put), puts);
    assert!(stored(&store).starts_with(b"{"), "a sealed bucket is JSON");
}

// AC-30
#[test]
fn a_sealed_members_commit_never_lands_and_its_sibling_does() {
    let (_e, store) = setup();
    let commits = commits(&store);
    commits.seal(BUCKET, "m1", true).unwrap();
    // A holder that read version 1 before the seal: its commit is refused.
    let mut both = swap("m1", 1, 2);
    both.extend(swap("m2", 1, 2));
    let out = commits.swap_all(BUCKET, both).unwrap();
    assert_eq!(out["m1"], MemberOutcome::Sealed);
    assert_eq!(out["m2"], MemberOutcome::Applied(2));
    assert_eq!(member(&store, "m1").version, 1);
    assert!(
        member(&store, "m1").sealed,
        "a sibling's swap keeps the seal"
    );
    assert!(stored(&store).starts_with(b"{"), "still JSON while sealed");
    // Through the member's commit register, the publish fails as sealed.
    let register = MemberRegister::new(Arc::clone(&commits), BUCKET, "m1");
    let err = register.swap(1, &commit(3)).unwrap_err();
    assert!(
        matches!(err, PublishError::Bucket(BucketError::Sealed { .. })),
        "{err:?}"
    );
    assert!(err.to_string().contains("sealed for a move"), "{err}");
    // Lifted, the member commits again and the bucket goes back to compact.
    commits.seal(BUCKET, "m1", false).unwrap();
    let out = commits.swap_all(BUCKET, swap("m1", 1, 4)).unwrap();
    assert_eq!(out["m1"], MemberOutcome::Applied(2));
    assert!(!member(&store, "m1").sealed);
    assert!(stored(&store).starts_with(b"OSBM"), "compact once unsealed");
}

// AC-30
#[test]
fn a_seal_over_another_nodes_write_reads_again_and_lands() {
    let (_e, store) = setup();
    let ours = commits(&store);
    let theirs = commits(&store);
    // Ours caches the manifest; theirs then moves it.
    ours.swap_all(BUCKET, swap("m2", 1, 2)).unwrap();
    theirs.swap_all(BUCKET, swap("m2", 2, 3)).unwrap();
    ours.seal(BUCKET, "m1", true).unwrap();
    assert!(member(&store, "m1").sealed);
    assert_eq!(member(&store, "m2").version, 3, "the other write is kept");
}

// AC-30
#[test]
fn a_seal_names_a_missing_bucket_or_member() {
    let (_e, store) = setup();
    let commits = commits(&store);
    assert!(matches!(
        commits.seal("bk-none", "m1", true),
        Err(BucketError::NoBucket { .. })
    ));
    assert!(matches!(
        commits.seal(BUCKET, "ghost", true),
        Err(BucketError::NotAMember { .. })
    ));
}

// AC-30
#[test]
fn a_seal_never_trusts_the_manifest_this_node_last_wrote() {
    let (_e, store) = setup();
    let ours = commits(&store);
    let theirs = commits(&store);
    // Ours seals, then another holder lifts: ours still caches it sealed.
    ours.seal(BUCKET, "m1", true).unwrap();
    theirs.seal(BUCKET, "m1", false).unwrap();
    ours.seal(BUCKET, "m1", true).unwrap();
    assert!(
        member(&store, "m1").sealed,
        "the seal was asked of the store"
    );
}
