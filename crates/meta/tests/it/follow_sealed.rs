//! docs/specs/serverless-clusters AC-33: a move's land reads whether each
//! leader shard is sealed, from its head or its bucket member's entry.

use oss_blob::{BlobStore, Emulator};
use oss_format::{BucketManifest, BucketMember, ShardHead, bucket_manifest_key};
use oss_meta::FollowCopy;
use std::sync::Arc;

const HEAD: &str = "leader/shards/00-logs#0";

fn head(uuid: &str, sealed: bool) -> Vec<u8> {
    ShardHead {
        index: "logs".to_owned(),
        shard: 0,
        term: 3,
        owner_node_id: Some("n1".to_owned()),
        owner_ephemeral_id: None,
        lease_expires_at_millis: 0,
        index_uuid: Some(uuid.to_owned()),
        writers: Vec::new(),
        sealed,
    }
    .to_bytes()
    .unwrap()
}

fn put(leader: &Emulator, key: &str, value: &[u8]) {
    let mut buf = vec![0u8; 1 << 16];
    match leader.read_register(key, &mut buf).unwrap() {
        Some(read) => {
            leader.swap_register(key, read.generation, value).unwrap();
        }
        None => {
            leader.create_register(key, value).unwrap();
        }
    }
}

fn copy(leader: &Arc<Emulator>, bucket: Option<&str>) -> FollowCopy {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 22, 1));
    FollowCopy::new(leader.clone(), "leader/", store, "follower/").with_leader_bucket(bucket)
}

#[test]
fn a_shard_with_its_own_head_is_sealed_by_its_head_for_its_incarnation() {
    let leader = Arc::new(Emulator::new(1 << 22, 1));
    let copy = copy(&leader, None);
    let mut buf = vec![0u8; 1 << 16];
    let at = ("logs", "U1", 0);
    assert!(!copy.leader_sealed(at, HEAD, &mut buf).unwrap(), "no head");
    put(&leader, HEAD, &head("U1", false));
    assert!(!copy.leader_sealed(at, HEAD, &mut buf).unwrap());
    put(&leader, HEAD, &head("U0", true));
    assert!(
        !copy.leader_sealed(at, HEAD, &mut buf).unwrap(),
        "other incarnation"
    );
    put(&leader, HEAD, &head("U1", true));
    assert!(copy.leader_sealed(at, HEAD, &mut buf).unwrap());
}

#[test]
fn a_member_is_sealed_by_its_entry_in_its_buckets_manifest() {
    let leader = Arc::new(Emulator::new(1 << 22, 1));
    let copy = copy(&leader, Some("b7"));
    let mut buf = vec![0u8; 1 << 16];
    let at = ("logs", "U1", 0);
    // The head is never read for a member.
    put(&leader, HEAD, &head("U1", true));
    assert!(
        !copy.leader_sealed(at, HEAD, &mut buf).unwrap(),
        "no manifest"
    );
    let key = bucket_manifest_key("leader/", "b7").unwrap();
    let member = BucketMember::first("logs", None).unwrap();
    for sealed in [false, true] {
        let value = BucketManifest::empty("b7")
            .unwrap()
            .with_member("U1", member.with_sealed(sealed))
            .unwrap()
            .encode()
            .unwrap();
        put(&leader, &key, &value);
        assert_eq!(copy.leader_sealed(at, HEAD, &mut buf).unwrap(), sealed);
    }
    let other = BucketManifest::empty("b7")
        .unwrap()
        .with_member("U2", member)
        .unwrap()
        .encode()
        .unwrap();
    put(&leader, &key, &other);
    assert!(
        copy.leader_sealed(at, HEAD, &mut buf).is_err(),
        "not a member"
    );
    // A member shard past 0 is refused, as every bucketed follow is.
    assert!(
        copy.leader_sealed(("logs", "U1", 1), HEAD, &mut buf)
            .is_err()
    );
}
