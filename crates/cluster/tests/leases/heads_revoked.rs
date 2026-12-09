//! Shard heads whose owner's claim stands but whose lease is revoked,
//! superseded or merely expired (docs/specs/lease-heartbeat, the takeover floor).

use std::sync::Arc;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::{Acquisition, ShardHeadStore};
use oss_cluster::{LeaseClock, LivenessOracle};

use crate::{BASE, Fleet, TTL, lease};

fn heads(fleet: &Fleet) -> ShardHeadStore {
    let store: Arc<dyn BlobStore> = fleet.store.clone();
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(fleet.node())));
    ShardHeadStore::new(store, BASE, clock, TTL, oracle).unwrap()
}

#[test]
fn a_shard_whose_owner_claim_stands_is_taken_once_its_lease_is_revoked() {
    let fleet = Fleet::new();
    let owner = lease("n1");
    fleet.node().renew(&owner).unwrap();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", None).unwrap();
    // The claim stands and the lease is live: refused, with one lease read
    // past the head's.
    let gets = fleet.count(S3Op::Get);
    let Acquisition::HeldByAnother(_) = heads.acquire("logs", 0, "n2", "en2", None).unwrap() else {
        panic!("refused while the lease stands");
    };
    assert_eq!(fleet.count(S3Op::Get) - gets, 2, "the head and the lease");
    // A verdict revokes the lease; the claim has not run out.
    fleet.node().revoke_dead("n1", &owner.ephemeral_id);
    // The refusal's answer is remembered for a second.
    fleet.clock.advance(1_001);
    let Acquisition::Won { head, taken_from } =
        heads.acquire("logs", 0, "n2", "en2", None).unwrap()
    else {
        panic!("taken at once");
    };
    assert_eq!(head.term, 2);
    assert_eq!(taken_from.as_deref(), Some("n1"));
}

#[test]
fn a_claim_that_stands_over_an_expired_but_unrevoked_lease_is_still_a_floor() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    // Taken late in the lease, so the claim outlives it.
    fleet.clock.advance(TTL - 1);
    heads.acquire("logs", 0, "n1", "en1", None).unwrap();
    fleet.clock.advance(2);
    let puts = fleet.count(S3Op::Put);
    let Acquisition::HeldByAnother(_) = heads.acquire("logs", 0, "n2", "en2", None).unwrap() else {
        panic!("the clock alone does not free a shard whose claim stands");
    };
    assert_eq!(
        fleet.count(S3Op::Put),
        puts,
        "nothing revoked, nothing written"
    );
    assert!(!fleet.lease("n1").unwrap().revoked);
}

#[test]
fn a_lease_of_a_later_process_frees_a_shard_whose_claim_stands() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", None).unwrap();
    // The node restarted: its lease now names another process.
    let mut later = oss_format::NodeLease::new("n1", "en1b", "an1", 0);
    later.set_roles(["search".to_owned()]);
    fleet.node().renew(&later).unwrap();
    let Acquisition::Won { taken_from, .. } = heads.acquire("logs", 0, "n2", "en2", None).unwrap()
    else {
        panic!("the process that held the claim is gone");
    };
    assert_eq!(taken_from.as_deref(), Some("n1"));
}

#[test]
fn many_refused_takes_of_one_owners_shards_read_its_lease_once() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    for shard in 0..5 {
        heads.acquire("logs", shard, "n1", "en1", None).unwrap();
    }
    let gets = fleet.count(S3Op::Get);
    for shard in 0..5 {
        let Acquisition::HeldByAnother(_) =
            heads.acquire("logs", shard, "n2", "en2", None).unwrap()
        else {
            panic!("refused");
        };
    }
    assert_eq!(
        fleet.count(S3Op::Get) - gets,
        5 + 1,
        "five heads and one lease"
    );
}
