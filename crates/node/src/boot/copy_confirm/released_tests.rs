//! The released-runs look over the in-process S3 emulator: which reads end
//! a released shard's runs and which leave them waiting.

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{FileLocation, IndexRecord, ManifestEntry, ShardRef, encode_manifest};
use oss_meta::{DeleteMode, DescriptorStore};

use super::*;

fn descriptors(s3: &Arc<Emulator>) -> DescriptorStore {
    DescriptorStore::new(
        Arc::clone(s3) as Arc<dyn BlobStore>,
        "",
        DeleteMode::Tombstone,
    )
    .expect("descriptors")
}

fn commits(s3: &Arc<Emulator>) -> DrainCommits {
    DrainCommits::new(descriptors(s3), Arc::clone(s3) as Arc<dyn BlobStore>, "")
}

/// Publishes a commit of shard 0 of `logs` (uuid `u1`) by `term`.
fn publish(s3: &Arc<Emulator>, term: u64) {
    let entries = [ManifestEntry {
        name: "_0.cfs",
        location: FileLocation::Whole { term_dir: "t=3" }.encode(),
        length: 10,
    }];
    let value = encode_manifest(term, Some("w"), &entries, -1, -1).expect("manifest");
    let at = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    s3.create_register(&at.manifest_key("").expect("key"), &value)
        .expect("published");
}

fn fate_of(s3: &Arc<Emulator>, uuid: &str, term: i64) -> Fate {
    fate(&commits(s3), ("logs", uuid, 0), term)
}

#[test]
fn runs_wait_while_the_index_stands_and_nothing_newer_published() {
    let s3 = Arc::new(Emulator::new(16 << 20, 3));
    descriptors(&s3)
        .create(
            &IndexRecord::new("logs", "u1", 1),
            1,
            &mut vec![0u8; 1 << 16],
        )
        .expect("created");
    assert_eq!(fate_of(&s3, "u1", 3), Fate::Wait, "no register yet");
    publish(&s3, 3);
    assert_eq!(fate_of(&s3, "u1", 3), Fate::Wait, "our own term's commit");
    assert_eq!(fate_of(&s3, "u1", 2), Fate::Done, "a newer term published");
}

#[test]
fn runs_end_once_the_index_is_gone_or_another() {
    let s3 = Arc::new(Emulator::new(16 << 20, 3));
    assert_eq!(fate_of(&s3, "u1", 3), Fate::Done, "no index");
    descriptors(&s3)
        .create(
            &IndexRecord::new("logs", "u2", 1),
            1,
            &mut vec![0u8; 1 << 16],
        )
        .expect("created");
    assert_eq!(
        fate_of(&s3, "u1", 3),
        Fate::Done,
        "another index by the name"
    );
    assert_eq!(fate_of(&s3, "u2", 3), Fate::Wait, "the index itself");
}

#[test]
fn a_shard_never_admitted_waits_for_its_index_to_go() {
    let s3 = Arc::new(Emulator::new(16 << 20, 3));
    descriptors(&s3)
        .create(
            &IndexRecord::new("logs", "u1", 1),
            1,
            &mut vec![0u8; 1 << 16],
        )
        .expect("created");
    publish(&s3, 9);
    assert_eq!(fate_of(&s3, "u1", i64::MAX), Fate::Wait);
}

fn requests(s3: &Emulator) -> u64 {
    S3Op::ALL.iter().map(|op| s3.meter().count(*op)).sum()
}

#[test]
fn a_look_costs_two_reads_and_one_more_once_the_index_is_gone() {
    let s3 = Arc::new(Emulator::new(16 << 20, 3));
    descriptors(&s3)
        .create(
            &IndexRecord::new("logs", "u1", 1),
            1,
            &mut vec![0u8; 1 << 16],
        )
        .expect("created");
    publish(&s3, 3);
    let looks = commits(&s3);
    let before = requests(&s3);
    assert_eq!(fate(&looks, ("logs", "u1", 0), 3), Fate::Wait);
    assert_eq!(requests(&s3) - before, 2, "the descriptor and the register");
    let before = requests(&s3);
    assert_eq!(fate(&looks, ("logs", "u9", 0), 3), Fate::Done);
    assert!(
        requests(&s3) - before <= 3,
        "a gone index reads its descriptor again"
    );
}
