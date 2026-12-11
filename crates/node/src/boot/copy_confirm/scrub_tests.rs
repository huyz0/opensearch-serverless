//! Tests of where the scrub copies a bad file again from.

// ARITH: test request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{FileLocation, IndexRecord, ManifestEntry, ShardRef, encode_manifest};
use oss_meta::{DeleteMode, DescriptorStore};

use super::*;
use crate::ebs_drain::Waiting;

fn commit(on_disks: Option<&[&str]>) -> Look {
    Look::Commit {
        term: 1,
        generation: 2,
        files: Arc::from(Vec::new()),
        on_disks: on_disks.map(|n| n.iter().map(|s| (*s).to_owned()).collect()),
    }
}

// docs/specs/ebs-accept AC-7 (EA-v-c)
#[test]
fn a_shard_on_node_disks_is_copied_from_its_commits_nodes_never_this_one() {
    assert_eq!(
        source(&commit(Some(&["h1", "me", "w"])), "me"),
        ScrubSource::Peers(vec!["h1".to_owned(), "w".to_owned()])
    );
    assert_eq!(source(&commit(None), "me"), ScrubSource::Unknown);
    assert_eq!(
        source(&Look::Wait(Waiting::Bucket), "me"),
        ScrubSource::Unknown
    );
    assert_eq!(
        source(&Look::Wait(Waiting::Restoring), "me"),
        ScrubSource::Unknown
    );
    assert_eq!(source(&Look::Gone, "me"), ScrubSource::Unknown);
    assert_eq!(
        source(&Look::Wait(Waiting::Error), "me"),
        ScrubSource::Unknown
    );
}

fn descriptors(s3: &Arc<Emulator>) -> DescriptorStore {
    let store = Arc::clone(s3) as Arc<dyn BlobStore>;
    DescriptorStore::new(store, "", DeleteMode::Tombstone).expect("descriptors")
}

fn create(s3: &Arc<Emulator>, name: &str, uuid: &str, settings: &[u8]) {
    let record = IndexRecord {
        settings,
        ..IndexRecord::new(name, uuid, 1)
    };
    descriptors(s3)
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
}

// docs/specs/ebs-accept AC-7 (EA-v-c)
#[test]
fn a_bad_file_goes_by_its_indexs_mode_read_once_found() {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    create(&s3, "hot", "u1", b"{}");
    let ebs = br#"{"index.serverless.storage.mode":"ebs"}"#;
    create(&s3, "disks", "u2", ebs);
    let entries = [ManifestEntry {
        name: "_0.si",
        location: FileLocation::Whole { term_dir: "t=3" }.encode(),
        length: 10,
    }];
    let manifest = encode_manifest(3, Some("w"), &entries, -1, -1).expect("manifest");
    let named = oss_format::manifest_with_holders(&manifest, &["h1", "me"]).expect("holders");
    let at = ShardRef {
        index: "disks",
        uuid: "u2",
        shard: 0,
    };
    s3.create_register(&at.manifest_key("").expect("key"), &named)
        .expect("published");
    let store = Arc::clone(&s3) as Arc<dyn BlobStore>;
    let sources = sources(DrainCommits::new(descriptors(&s3), store, ""), "me");
    let gets = || s3.meter().count(S3Op::Get);
    let before = gets();
    assert_eq!(sources(("hot", "u1", "0")), ScrubSource::Store);
    assert_eq!(sources(("hot", "u1", "0")), ScrubSource::Store);
    assert_eq!(gets() - before, 1, "one descriptor read, remembered");
    let peers = ScrubSource::Peers(vec!["h1".to_owned(), "w".to_owned()]);
    assert_eq!(sources(("disks", "u2", "0")), peers);
    assert_eq!(sources(("disks", "u2", "0")), peers);
    assert_eq!(gets() - before, 6, "its mode once, then a look (2) each");
    // An index not found (gone, another uuid, or not seen yet) is never
    // remembered as in the object store.
    let before = gets();
    assert_eq!(sources(("hot", "u9", "0")), ScrubSource::Unknown);
    assert_eq!(sources(("later", "u3", "0")), ScrubSource::Unknown);
    create(&s3, "later", "u3", ebs);
    assert_eq!(
        sources(("later", "u3", "0")),
        ScrubSource::Peers(Vec::new())
    );
    assert_eq!(sources(("hot", "u1", "x")), ScrubSource::Unknown);
    assert!(gets() > before);
}
