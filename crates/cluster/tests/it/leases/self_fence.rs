//! A node holds its own lease good only until a peer could take over from
//! it (docs/specs/zone-loss-takeover/SPEC.md, Z17): two renewals behind
//! while it answers heartbeats, and not at all once it learnt it was
//! revoked, until a renewal lands.

use std::sync::Arc;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::{LeaseClock, Membership};

use crate::leases::{BASE, Fleet, T0, TTL, TestClock, lease};

/// The instant, after a renewal at `at`, a node answering heartbeats stops
/// holding its lease good: two thirds of the lifetime, less the margin.
fn fence_at(node: &Membership, at: i64) -> i64 {
    at + TTL * 2 / 3 - node.skew_margin_millis()
}

// docs/specs/zone-loss-takeover AC-22
#[test]
fn a_node_answering_heartbeats_stops_holding_its_lease_two_renewals_behind() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.set_heartbeat_advertised(true);
    node.renew(&lease("n1")).unwrap();
    let end = fence_at(&node, T0);
    assert!(node.self_valid_at(end - 1));
    assert!(!node.self_valid_at(end), "stops before the peers' mark");
    let other = fleet.node();
    other.renew(&lease("n2")).unwrap();
    let expiry_end = T0 + TTL - other.skew_margin_millis();
    assert!(
        other.self_valid_at(expiry_end - 1),
        "without the role, the expiry"
    );
    assert!(!other.self_valid_at(expiry_end));
    assert!(!node.self_lapsed_at(end), "lapsed still means the expiry");
}

// docs/specs/zone-loss-takeover AC-22
#[test]
fn every_peer_within_the_skew_finds_the_lease_missed_only_after_the_holder_stopped() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.set_heartbeat_advertised(true);
    node.renew(&lease("n1")).unwrap();
    let skew = node.skew_margin_millis();
    let held = fleet.lease("n1").unwrap();
    let mut missed = 0;
    for offset in [-skew, -skew / 2, 0, skew / 2, skew] {
        // A peer whose clock reads `offset` more than the holder's.
        let clock = TestClock::at(T0 + offset);
        let peer = Membership::new(
            fleet.store.clone() as Arc<dyn BlobStore>,
            BASE,
            clock.clone() as Arc<dyn LeaseClock>,
            fleet.config(false),
        )
        .unwrap();
        for step in (0..TTL).step_by(50) {
            clock.advance(50);
            let holder_now = T0 + step + 50;
            if peer.missed_renewal(&held) {
                missed += 1;
                assert!(
                    !node.self_valid_at(holder_now),
                    "offset {offset}: a peer may revoke at {holder_now} while the holder holds"
                );
            }
        }
    }
    assert!(missed > 0, "the peers reached their mark");
}

// docs/specs/zone-loss-takeover AC-22
#[test]
fn a_renewal_that_failed_and_landed_on_its_retry_leaves_no_gap() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.set_heartbeat_advertised(true);
    node.renew(&lease("n1")).unwrap();
    fleet.clock.advance(TTL / 3);
    fleet.store.fail_next(S3Op::Put, 1);
    assert!(node.renew(&lease("n1")).is_err());
    assert!(node.renewal_failing());
    assert!(
        node.self_valid_at(fleet.clock.now()),
        "a failed renewal is no fence"
    );
    fleet.clock.advance(5_000);
    let landed = fleet.clock.now();
    assert!(
        node.self_valid_at(landed),
        "the first renewal still covers the retry"
    );
    node.renew(&lease("n1")).unwrap();
    for t in (landed..fence_at(&node, landed)).step_by(500) {
        assert!(node.self_valid_at(t), "held good at {}", t - T0);
    }
    assert!(!node.self_valid_at(fence_at(&node, landed)));
}

// docs/specs/zone-loss-takeover AC-22
#[test]
fn a_revoked_renewal_or_a_dead_notice_stops_it_at_once_until_a_renewal_lands() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.renew(&lease("n1")).unwrap();
    fleet.node().revoke_dead("n1", "en1");
    assert!(node.self_valid_at(fleet.clock.now()), "not yet told");
    assert!(node.renew(&lease("n1")).is_err());
    assert!(!node.self_valid_at(fleet.clock.now()), "found revoked");
    node.renew(&lease("n1")).unwrap();
    assert!(
        node.self_valid_at(fleet.clock.now()),
        "back once one landed"
    );
    let requests = fleet.total();
    node.heard_revoked();
    assert!(!node.self_valid_at(fleet.clock.now()), "told revoked");
    assert!(node.take_renewal_request(), "and renews at the next tick");
    assert_eq!(fleet.total(), requests, "with no request");
    node.renew(&lease("n1")).unwrap();
    assert!(node.self_valid_at(fleet.clock.now()));
}
