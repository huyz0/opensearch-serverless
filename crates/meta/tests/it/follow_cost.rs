//! docs/specs/replication AC-13: what one follow step costs, on both sides.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest_with_docs};
use oss_meta::{CopyBuffers, FollowCopy, Followed};

const LEADER_BASE: &str = "leader/";
const BASE: &str = "follower/";
const LEADER: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "Lu1",
    shard: 0,
};

/// `body` as a Lucene file: the bytes, then a footer whose CRC covers all
/// but its last eight bytes.
fn lucene(body: &[u8]) -> Vec<u8> {
    let mut file = body.to_vec();
    file.extend_from_slice(&[0xC0, 0x28, 0x93, 0xE8, 0, 0, 0, 0]);
    let crc = crc32fast::hash(&file);
    file.extend_from_slice(&u64::from(crc).to_be_bytes());
    file
}

/// The leader publishing `files` whole in `t=<term>`.
fn publish(leader: &Emulator, term: u64, files: &[(&str, &[u8])]) {
    let term_dir = format!("t={term}");
    let mut named = Vec::new();
    for (name, body) in files {
        let bytes = lucene(body);
        let whole = FileLocation::Whole {
            term_dir: &term_dir,
        };
        let (key, _) = LEADER.blob_key(LEADER_BASE, name, &whole).unwrap();
        leader
            .put(&key, &mut SliceSource::new(&bytes), &mut vec![0u8; 1 << 16])
            .unwrap();
        named.push((*name, whole.encode(), u64::try_from(bytes.len()).unwrap()));
    }
    let entries: Vec<ManifestEntry<'_>> = named
        .iter()
        .map(|(name, location, length)| ManifestEntry {
            name,
            location: location.clone(),
            length: *length,
        })
        .collect();
    let value =
        encode_manifest_with_docs(term, Some("rust-1"), &entries, 7, 2, None, Some(5)).unwrap();
    let key = LEADER.manifest_key(LEADER_BASE).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    match leader.read_register(&key, &mut buf).unwrap() {
        Some(read) => {
            leader.swap_register(&key, read.generation, &value).unwrap();
        }
        None => {
            leader.create_register(&key, &value).unwrap();
        }
    }
}

fn step(copy: &FollowCopy) -> Followed {
    let (mut read, mut write) = (vec![0u8; 1 << 12], vec![0u8; 1 << 12]);
    copy.follow_shard(
        ("logs", "Lu1", 0),
        ("logs-copy", "Fu1", 0),
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| false,
        &|| true,
    )
    .unwrap()
}

/// Requests of both stores by kind: reads, writes, lists and deletes.
fn counts(stores: &[&Emulator]) -> [u64; 4] {
    let mut out = [0u64; 4];
    for store in stores {
        for op in S3Op::ALL {
            let n = store.meter().count(op);
            let at = match op {
                S3Op::List => 2,
                S3Op::Delete => 3,
                S3Op::Put | S3Op::Copy => 1,
                _ => 0,
            };
            out[at] = out[at].saturating_add(n);
        }
    }
    out
}

#[test]
fn a_step_that_copies_one_new_file_costs_its_rows_and_lists_nothing() {
    let leader = Arc::new(Emulator::new(1 << 22, 1));
    let follower = Arc::new(Emulator::new(1 << 22, 1));
    publish(&leader, 3, &[("_0.cfs", b"compound"), ("_0.si", b"info")]);
    let copy = FollowCopy::new(
        Arc::clone(&leader) as Arc<dyn BlobStore>,
        LEADER_BASE,
        Arc::clone(&follower) as Arc<dyn BlobStore>,
        BASE,
    );
    assert!(matches!(step(&copy), Followed::Landed { files: 2, .. }));
    // A merge: `_0.si` dropped, `_1.cfs` added.
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    let before = counts(&[&leader, &follower]);
    assert!(matches!(
        step(&copy),
        Followed::Landed {
            term: 2,
            files: 1,
            ..
        }
    ));
    let after = counts(&[&leader, &follower]);
    let detail = "a follow step after a leader commit that added one file";
    oss_testkit::budget::check("replication.step.gets", after[0] - before[0], detail);
    oss_testkit::budget::check("replication.step.puts", after[1] - before[1], detail);
    oss_testkit::budget::check("replication.step.lists", after[2] - before[2], detail);
    assert_eq!(
        after[3], before[3],
        "a step deletes nothing; the janitor does"
    );
}
