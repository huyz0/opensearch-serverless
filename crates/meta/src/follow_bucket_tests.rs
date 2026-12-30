//! One read of a leader bucket stepping its members' followers
//! ([`crate::LeaderBucket`]); compiled only under `#[cfg(test)]`.

use oss_blob::S3Op;

use super::*;
use crate::LeaderBucket;

/// Every request `store` served.
fn served(store: &Emulator) -> u64 {
    S3Op::ALL.iter().map(|op| store.meter().count(*op)).sum()
}

/// Reads the bucket once.
fn read(copy: &FollowCopy) -> Option<LeaderBucket> {
    let mut buf = vec![0u8; 1 << 16];
    let (len, generation) = copy.read_leader_bucket(BUCKET, &mut buf).unwrap()?;
    Some(LeaderBucket::of(&buf[..len], generation).unwrap())
}

/// A step of the follower from `commit`, remembering in `seen`.
fn given(
    copy: &FollowCopy,
    commit: Option<(Vec<u8>, u64)>,
    seen: &mut Seen,
) -> Result<Followed, RestoreError> {
    let (mut read, mut write) = (vec![0u8; 16], vec![0u8; 16]);
    copy.follow_shard_given(
        (LEADER, FOLLOWER),
        commit,
        &mut vec![0u8; 1 << 16],
        &mut CopyBuffers {
            read: &mut read,
            write: &mut write,
        },
        (&|| false, &|| true),
        seen,
        true,
    )
}

/// Adds another member, `uuid`, to the bucket, with a copy of the leader's
/// commit as its own: the register moves while the leader's member entry
/// stays as it was.
fn another_member_publishes(leader: &Emulator, uuid: &str) {
    let key = bucket_manifest_key(LEADER_BASE, BUCKET).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = leader.read_register(&key, &mut buf).unwrap().unwrap();
    let manifest = BucketManifest::parse(&buf[..read.len]).unwrap();
    let commit = manifest.member(LEADER.1).unwrap().commit.clone();
    let entry = BucketMember::first("other", commit).unwrap();
    let value = manifest.with_member(uuid, entry).unwrap().encode().unwrap();
    leader.swap_register(&key, read.generation, &value).unwrap();
}

#[test]
fn a_busy_bucket_steps_an_unchanged_member_from_one_read_and_nothing_more() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let copy = bucket_copier(&leader, &follower);
    let mut seen = Seen::default();
    let bucket = read(&copy).unwrap();
    let commit = bucket.commit_of(BUCKET, LEADER.1).unwrap();
    assert!(matches!(
        given(&copy, commit, &mut seen),
        Ok(Followed::Landed { .. })
    ));
    // Two other members publish: the register moves twice, this member's
    // commit does not.
    another_member_publishes(&leader, "Ou1");
    another_member_publishes(&leader, "Ou2");
    let before = (served(&leader), served(&follower));
    let bucket = read(&copy).unwrap();
    assert_eq!(served(&leader) - before.0, 1, "the one bucket read");
    let commit = bucket.commit_of(BUCKET, LEADER.1).unwrap();
    assert_eq!(
        given(&copy, commit, &mut seen).unwrap(),
        Followed::Unchanged { term: 1 }
    );
    assert_eq!(
        (served(&leader), served(&follower)),
        (before.0 + 1, before.1),
        "an unchanged member costs nothing past the bucket read"
    );
}

#[test]
fn a_member_whose_commit_moved_is_stepped_in_full() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let copy = bucket_copier(&leader, &follower);
    let mut seen = Seen::default();
    let commit = read(&copy).unwrap().commit_of(BUCKET, LEADER.1).unwrap();
    given(&copy, commit, &mut seen).unwrap();
    let first = seen.leader;
    // The member publishes again: a new commit, a new digest.
    publish(&leader, 4, &[("_0.cfs", b"compound"), ("_1.cfs", b"more")]);
    into_bucket(&leader, BUCKET, true, true);
    let commit = read(&copy).unwrap().commit_of(BUCKET, LEADER.1).unwrap();
    let done = given(&copy, commit, &mut seen).unwrap();
    assert!(landed_names(&done).iter().any(|n| n == "_1.cfs"));
    assert_ne!(seen.leader, first);
}

#[test]
fn a_bucket_read_refuses_a_member_it_does_not_name_or_another_bucket() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let bucket = read(&bucket_copier(&leader, &follower)).unwrap();
    let key = bucket_manifest_key(LEADER_BASE, BUCKET).unwrap();
    let at = leader
        .read_register(&key, &mut vec![0u8; 1 << 16])
        .unwrap()
        .unwrap();
    assert_eq!(bucket.generation(), at.generation);
    let gone = bucket.commit_of(BUCKET, "Xu9").expect_err("not named");
    assert!(gone.to_string().contains("not a member"), "{gone}");
    let other = bucket.commit_of("b8", LEADER.1).expect_err("other bucket");
    assert!(other.to_string().contains("not a member"), "{other}");
}

#[test]
fn a_bucket_that_published_nothing_reads_none_and_a_member_without_a_commit_has_none() {
    let (leader, follower) = stores();
    let copy = bucket_copier(&leader, &follower);
    assert!(read(&copy).is_none());
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, false, true);
    let commit = read(&copy).unwrap().commit_of(BUCKET, LEADER.1).unwrap();
    assert!(commit.is_none());
    let mut seen = Seen::default();
    assert_eq!(given(&copy, commit, &mut seen).unwrap(), Followed::NoCommit);
}

#[test]
fn a_member_another_member_s_bad_commit_does_not_fail() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let copy = bucket_copier(&leader, &follower);
    let bucket = read(&copy).unwrap();
    // The same register with a member whose commit is not a manifest: a
    // reader that decodes only its own member still reads its commit.
    let key = bucket_manifest_key(LEADER_BASE, BUCKET).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let at = leader.read_register(&key, &mut buf).unwrap().unwrap();
    let text = String::from_utf8(buf[..at.len].to_vec()).unwrap();
    assert!(text.starts_with('{'), "a JSON manifest: {text}");
    let mine = bucket.commit_of(BUCKET, LEADER.1).unwrap().unwrap().0;
    let doctored = text.replacen(
        "\"members\":{",
        "\"members\":{\"Bad1\":{\"index_name\":\"bad\",\"version\":1,\"commit\":\"not a commit\"},",
        1,
    );
    assert_ne!(doctored, text, "a member was added");
    let doctored = LeaderBucket::of(doctored.as_bytes(), at.generation).unwrap();
    assert_eq!(
        doctored.commit_of(BUCKET, LEADER.1).unwrap().unwrap().0,
        mine
    );
}

#[test]
fn a_given_commit_for_a_shard_past_the_first_is_refused() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let copy = bucket_copier(&leader, &follower);
    let commit = read(&copy).unwrap().commit_of(BUCKET, LEADER.1).unwrap();
    let (mut r, mut w) = (vec![0u8; 16], vec![0u8; 16]);
    let mut seen = Seen::default();
    let refused = copy
        .follow_shard_given(
            ((LEADER.0, LEADER.1, 1), (FOLLOWER.0, FOLLOWER.1, 1)),
            commit,
            &mut vec![0u8; 1 << 16],
            &mut CopyBuffers {
                read: &mut r,
                write: &mut w,
            },
            (&|| false, &|| true),
            &mut seen,
            true,
        )
        .expect_err("one shard");
    assert!(refused.to_string().contains("one shard"), "{refused}");
    assert!(manifest(&follower).is_none());
}

#[test]
fn a_seen_step_says_which_commit_would_cost_nothing_more() {
    let (leader, follower) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let copy = bucket_copier(&leader, &follower);
    let commit = read(&copy).unwrap().commit_of(BUCKET, LEADER.1).unwrap();
    let bytes = commit.clone().unwrap().0;
    let mut seen = Seen::default();
    assert!(!seen.unchanged(&bytes));
    given(&copy, commit, &mut seen).unwrap();
    assert!(seen.unchanged(&bytes));
    assert!(!seen.unchanged(b"another"));
    let leader_only = Seen {
        follower: None,
        ..seen
    };
    assert!(!leader_only.unchanged(&bytes));
}

#[test]
fn what_a_read_keeps_is_the_register_or_its_body_decompressed() {
    let (leader, _) = stores();
    publish(&leader, 3, &[("_0.cfs", b"compound")]);
    into_bucket(&leader, BUCKET, true, true);
    let key = bucket_manifest_key(LEADER_BASE, BUCKET).unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let at = leader.read_register(&key, &mut buf).unwrap().unwrap();
    let json = buf[..at.len].to_vec();
    assert_eq!(LeaderBucket::kept_length(&json), json.len());
    let manifest = BucketManifest::parse(&json).unwrap();
    let packed = manifest
        .encode_compact(oss_format::ManifestCodec::Zstd)
        .unwrap();
    let plain = manifest
        .encode_compact(oss_format::ManifestCodec::None)
        .unwrap();
    assert_eq!(
        LeaderBucket::kept_length(&packed),
        plain.len().max(packed.len())
    );
    let kept = LeaderBucket::of(&packed, 7).unwrap();
    assert_eq!(kept.generation(), 7);
    assert_eq!(
        kept.commit_of(BUCKET, LEADER.1).unwrap(),
        LeaderBucket::of(&plain, 7)
            .unwrap()
            .commit_of(BUCKET, LEADER.1)
            .unwrap()
    );
}
