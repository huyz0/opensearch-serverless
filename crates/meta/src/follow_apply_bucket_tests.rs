//! Steps from a leader that is a member of a shared bucket, whose commit is
//! its entry in `buckets/<id>/manifest`; compiled only under
//! `#[cfg(test)]`.

use oss_format::{BucketManifest, BucketMember, bucket_manifest_key};

use super::*;

const BUCKET: &str = "b7";

/// Moves the leader shard's commit into its bucket's manifest as a member
/// of `bucket`, with `commit` or none, and drops its shard register.
fn into_bucket(leader: &Emulator, bucket: &str, with_commit: bool, member: bool) {
    let key = at(LEADER).manifest_key(LEADER_BASE).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = leader.read_register(&key, &mut buf).unwrap().unwrap();
    let commit = buf[..read.len].to_vec();
    assert!(leader.delete_register(&key, read.generation).unwrap());
    let mut manifest = BucketManifest::empty(bucket).unwrap();
    if member {
        let entry = BucketMember::first(LEADER.0, with_commit.then_some(commit)).unwrap();
        manifest = manifest.with_member(LEADER.1, entry).unwrap();
    }
    let value = manifest.encode().unwrap();
    let key = bucket_manifest_key(LEADER_BASE, BUCKET).unwrap();
    match leader.read_register(&key, &mut buf).unwrap() {
        Some(read) => {
            leader.swap_register(&key, read.generation, &value).unwrap();
        }
        None => {
            leader.create_register(&key, &value).unwrap();
        }
    }
}

fn bucket_copier(leader: &Arc<Emulator>, follower: &Arc<Emulator>) -> FollowCopy {
    copier(leader, follower).with_leader_bucket(Some(BUCKET))
}

#[test]
fn a_bucket_member_is_followed_from_its_bucket_manifest_packed_files_too() {
    let (leader, follower) = stores();
    // `_0.si` lies in a node pack, as a member publishes small files.
    publish(&leader, 3, &[("_0.cfs", b"compound"), ("_0.si", b"info")]);
    into_bucket(&leader, BUCKET, true, true);
    let done = step(&bucket_copier(&leader, &follower)).unwrap();
    assert_eq!(landed_names(&done), ["_0.cfs", "_0.si"]);
    assert_eq!(follower_file(&follower, "_0.cfs"), lucene(b"compound"));
    assert_eq!(follower_file(&follower, "_0.si"), lucene(b"info"));
    // A second step with the same commit reads two registers, as for a shard.
    let copy = bucket_copier(&leader, &follower);
    assert_eq!(step(&copy).unwrap(), Followed::Unchanged { term: 1 });
}

#[test]
fn a_bucket_member_with_no_commit_yet_has_nothing_to_follow() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, false, true);
    assert_eq!(
        step(&bucket_copier(&leader, &follower)).unwrap(),
        Followed::NoCommit
    );
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_leader_its_bucket_no_longer_names_fails_the_step_and_lands_nothing() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, false);
    let refused = step(&bucket_copier(&leader, &follower)).expect_err("not a member");
    assert!(refused.to_string().contains("not a member"), "{refused}");
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_bucket_manifest_of_another_bucket_fails_the_step() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    // The register at `b7` says it is the manifest of `b8`.
    into_bucket(&leader, "b8", true, true);
    let refused = step(&bucket_copier(&leader, &follower)).expect_err("another bucket");
    assert!(refused.to_string().contains("not a member"), "{refused}");
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_bucket_with_no_manifest_yet_has_nothing_to_follow() {
    let (leader, follower) = stores();
    assert_eq!(
        step(&bucket_copier(&leader, &follower)).unwrap(),
        Followed::NoCommit
    );
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_bucket_member_shard_past_the_first_is_refused() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    let refused = bucket_copier(&leader, &follower)
        .follow_shard(
            (LEADER.0, LEADER.1, 1),
            (FOLLOWER.0, FOLLOWER.1, 1),
            &mut vec![0u8; 1 << 16],
            &mut CopyBuffers {
                read: &mut read,
                write: &mut write,
            },
            &|| false,
            &|| true,
        )
        .expect_err("one shard");
    assert!(refused.to_string().contains("one shard"), "{refused}");
}

#[path = "follow_bucket_tests.rs"]
mod shared_read;
