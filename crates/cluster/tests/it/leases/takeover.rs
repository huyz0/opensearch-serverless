//! docs/specs/lease-heartbeat AC-1: how long a lost host's shard waits for a
//! successor, with the anchor stamping its lease for five lease times, on a
//! simulated clock (the lease time is `TTL`, 60 s in a node and 30 s here, so
//! the bounds are written in it). With a verdict it is the verdict (suspect
//! 15 s plus probe 2 s) and one acquire: the head's claim is no floor once
//! the lease is revoked. Without one it is the
//! anchor, and the successor takes the shard the moment the lease has run
//! out, no more than anchor plus claim (360 s).

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::heads::{Acquisition, ShardHeadStore};
use oss_cluster::lease::DeadOutcome;
use oss_cluster::{LeaseClock, LivenessOracle};

use crate::leases::{BASE, Fleet, TTL, lease};

const ANCHOR: i64 = 5 * TTL;
const SUSPECT_AFTER: i64 = 15_000;
const PROBE: i64 = 2_000;

fn heads(fleet: &Fleet) -> ShardHeadStore {
    let store: Arc<dyn BlobStore> = fleet.store.clone();
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(fleet.node())));
    ShardHeadStore::new(store, BASE, clock, TTL, oracle).unwrap()
}

/// n1 holds `logs[0]` and its lease for the anchor, then is lost at the
/// instant it last renewed; the clock is at that instant.
fn lost_host(fleet: &Fleet) -> ShardHeadStore {
    let owner = fleet.node();
    owner.set_stamp_lifetime(Some(ANCHOR));
    owner.renew(&lease("n1")).unwrap();
    let heads = heads(fleet);
    assert!(matches!(
        heads.acquire("logs", 0, "n1", "en1", None).unwrap(),
        Acquisition::Won { .. }
    ));
    heads
}

fn takes(heads: &ShardHeadStore) -> bool {
    matches!(
        heads.acquire("logs", 0, "n2", "en2", None).unwrap(),
        Acquisition::Won { .. }
    )
}

#[test]
fn with_a_verdict_a_lost_hosts_shard_is_taken_at_once_though_its_claim_stands() {
    let fleet = Fleet::new();
    let heads = lost_host(&fleet);
    let lost_at = fleet.clock.now();
    // The watchers hear nothing for 15 s, the probes take 2 s, then a verdict.
    fleet.clock.advance(SUSPECT_AFTER + PROBE);
    assert!(
        !takes(&heads),
        "no verdict yet and the claim stands: nothing is taken"
    );
    let watcher = fleet.node();
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Revoked);
    // The refusal above is remembered for a second.
    fleet.clock.advance(1_001);
    assert!(
        takes(&heads),
        "the lease is revoked: taken with the claim still standing"
    );
    assert!(
        fleet.clock.now() - lost_at < TTL,
        "inside suspect + probe, before the claim would have lapsed"
    );
}

#[test]
fn without_a_verdict_the_shard_waits_for_the_anchor_and_is_taken_at_once_when_it_ends() {
    let fleet = Fleet::new();
    let heads = lost_host(&fleet);
    let lost_at = fleet.clock.now();
    fleet.clock.advance(TTL + 1);
    assert!(
        !takes(&heads),
        "the claim lapsed but the lease is stamped for the anchor"
    );
    fleet.clock.advance(ANCHOR - TTL - 2);
    assert!(!takes(&heads), "a millisecond before the anchor ends");
    fleet.clock.advance(1);
    assert!(takes(&heads), "the anchor ended: taken");
    assert!(
        fleet.clock.now() - lost_at <= ANCHOR + TTL,
        "inside anchor plus claim"
    );
}
