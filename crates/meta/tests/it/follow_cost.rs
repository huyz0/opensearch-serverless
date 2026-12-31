//! docs/specs/replication AC-13: what one follow step costs, on both sides.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_format::{
    BucketManifest, BucketMember, FileLocation, ManifestEntry, ShardRef, bucket_manifest_key,
    encode_manifest_with_docs,
};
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

/// Moves the leader shard's published commit into the manifest of bucket
/// `b7` as its member's entry, as a bucketed leader holds it.
fn into_bucket(leader: &Emulator) {
    let key = LEADER.manifest_key(LEADER_BASE).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = leader.read_register(&key, &mut buf).unwrap().unwrap();
    let commit = buf[..read.len].to_vec();
    assert!(leader.delete_register(&key, read.generation).unwrap());
    let member = BucketMember::first(LEADER.index, Some(commit)).unwrap();
    let value = BucketManifest::empty("b7")
        .unwrap()
        .with_member(LEADER.uuid, member)
        .unwrap()
        .encode()
        .unwrap();
    let key = bucket_manifest_key(LEADER_BASE, "b7").unwrap();
    match leader.read_register(&key, &mut buf).unwrap() {
        Some(read) => {
            leader.swap_register(&key, read.generation, &value).unwrap();
        }
        None => {
            leader.create_register(&key, &value).unwrap();
        }
    }
}

/// A second step's requests, reads, writes, lists and deletes, from a
/// leader with shard registers or, `bucketed`, a member of a bucket.
fn second_step(bucketed: bool) -> [u64; 4] {
    let leader = Arc::new(Emulator::new(1 << 22, 1));
    let follower = Arc::new(Emulator::new(1 << 22, 1));
    let publish_as = |term, files: &[(&str, &[u8])]| {
        publish(&leader, term, files);
        if bucketed {
            into_bucket(&leader);
        }
    };
    publish_as(3, &[("_0.cfs", b"compound"), ("_0.si", b"info")]);
    let copy = FollowCopy::new(
        Arc::clone(&leader) as Arc<dyn BlobStore>,
        LEADER_BASE,
        Arc::clone(&follower) as Arc<dyn BlobStore>,
        BASE,
    )
    .with_leader_bucket(bucketed.then_some("b7"));
    assert!(matches!(step(&copy), Followed::Landed { files: 2, .. }));
    // A merge: `_0.si` dropped, `_1.cfs` added.
    publish_as(4, &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")]);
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
    std::array::from_fn(|i| after[i].saturating_sub(before[i]))
}

#[test]
fn a_step_that_copies_one_new_file_costs_its_rows_and_lists_nothing() {
    for bucketed in [false, true] {
        let spent = second_step(bucketed);
        let detail = if bucketed {
            "a follow step of a bucket member after a leader commit that added one file"
        } else {
            "a follow step after a leader commit that added one file"
        };
        oss_testkit::budget::check("replication.step.gets", spent[0], detail);
        oss_testkit::budget::check("replication.step.puts", spent[1], detail);
        oss_testkit::budget::check("replication.step.lists", spent[2], detail);
        assert_eq!(spent[3], 0, "a step deletes nothing; the janitor does");
    }
}

/// A round of an unchanged shard whose last step's reads are remembered:
/// its requests, reads, writes, lists and deletes, from a leader with
/// shard registers or, `bucketed`, a member of a bucket.
fn remembered_round(bucketed: bool) -> [u64; 4] {
    let leader = Arc::new(Emulator::new(1 << 22, 1));
    let follower = Arc::new(Emulator::new(1 << 22, 1));
    publish(&leader, 3, &[("_0.cfs", b"compound"), ("_0.si", b"info")]);
    if bucketed {
        into_bucket(&leader);
    }
    let copy = FollowCopy::new(
        Arc::clone(&leader) as Arc<dyn BlobStore>,
        LEADER_BASE,
        Arc::clone(&follower) as Arc<dyn BlobStore>,
        BASE,
    )
    .with_leader_bucket(bucketed.then_some("b7"));
    let mut seen = oss_meta::Seen::default();
    let round = |seen: &mut oss_meta::Seen| {
        copy.follow_shard_seen(
            (("logs", "Lu1", 0), ("logs-copy", "Fu1", 0)),
            &mut vec![0u8; 1 << 16],
            &mut CopyBuffers {
                read: &mut [],
                write: &mut [],
            },
            (&|| false, &|| true),
            seen,
            true,
        )
        .unwrap()
    };
    let mut buffers = (vec![0u8; 1 << 12], vec![0u8; 1 << 12]);
    let landed = copy
        .follow_shard_seen(
            (("logs", "Lu1", 0), ("logs-copy", "Fu1", 0)),
            &mut vec![0u8; 1 << 16],
            &mut CopyBuffers {
                read: &mut buffers.0,
                write: &mut buffers.1,
            },
            (&|| false, &|| true),
            &mut seen,
            true,
        )
        .unwrap();
    assert!(matches!(landed, Followed::Landed { .. }), "{landed:?}");
    let before = counts(&[&leader, &follower]);
    assert!(matches!(round(&mut seen), Followed::Unchanged { term: 1 }));
    let after = counts(&[&leader, &follower]);
    std::array::from_fn(|i| after[i].saturating_sub(before[i]))
}

#[test]
fn a_round_of_an_unchanged_shard_reads_only_the_leader_commit() {
    for bucketed in [false, true] {
        let spent = remembered_round(bucketed);
        let detail = if bucketed {
            "a stream round of an unchanged bucket member whose last step is remembered"
        } else {
            "a stream round of an unchanged shard whose last step is remembered"
        };
        oss_testkit::budget::check("replication.round.gets", spent[0], detail);
        oss_testkit::budget::check("replication.round.puts", spent[1], detail);
        oss_testkit::budget::check("replication.round.lists", spent[2], detail);
        assert_eq!(spent[3], 0, "a round deletes nothing");
    }
}

// docs/specs/serverless-clusters AC-33: a move's land fences each follower
// manifest by swapping it to its own bytes; a step that read the manifest
// before the fence lands nothing.
#[test]
fn a_step_that_read_the_follower_before_a_fence_lands_nothing() {
    let leader = Arc::new(Emulator::new(1 << 22, 1));
    let follower = Arc::new(Emulator::new(1 << 22, 1));
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    let copy = FollowCopy::new(
        Arc::clone(&leader) as Arc<dyn BlobStore>,
        LEADER_BASE,
        Arc::clone(&follower) as Arc<dyn BlobStore>,
        BASE,
    );
    assert!(matches!(step(&copy), Followed::Landed { .. }));
    publish(
        &leader,
        4,
        &[("_0.cfs", b"compound"), ("_1.cfs", b"merged")],
    );
    let key = ShardRef {
        index: "logs-copy",
        uuid: "Fu1",
        shard: 0,
    }
    .manifest_key(BASE)
    .unwrap();
    let before = {
        let mut buf = vec![0u8; 1 << 16];
        let read = follower.read_register(&key, &mut buf).unwrap().unwrap();
        buf[..read.len].to_vec()
    };
    // The fence lands between the step's read of the follower and its swap.
    let fence = || {
        let mut buf = vec![0u8; 1 << 16];
        let read = follower.read_register(&key, &mut buf).unwrap().unwrap();
        follower
            .swap_register(&key, read.generation, &buf[..read.len])
            .unwrap();
        true
    };
    let (mut read, mut write) = (vec![0u8; 1 << 12], vec![0u8; 1 << 12]);
    let stepped = copy.follow_shard(
        ("logs", "Lu1", 0),
        ("logs-copy", "Fu1", 0),
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        &|| false,
        &fence,
    );
    assert!(
        matches!(stepped, Err(oss_meta::RestoreError::Conflict { .. })),
        "{stepped:?}"
    );
    let mut buf = vec![0u8; 1 << 16];
    let read = follower.read_register(&key, &mut buf).unwrap().unwrap();
    assert_eq!(buf[..read.len], before[..], "the fenced manifest stands");
}
