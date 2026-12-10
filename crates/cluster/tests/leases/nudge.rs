//! docs/specs/lease-heartbeat AC-5: a node that is told it was revoked, or
//! finds out, renews at its next tick and not at its next renewal.

use oss_cluster::ClusterError;

use crate::{Fleet, lease};

#[test]
fn no_renewal_is_asked_for_until_one_is_requested_and_it_is_taken_once() {
    let fleet = Fleet::new();
    let node = fleet.node();
    assert!(!node.take_renewal_request());
    node.request_renewal();
    assert!(node.take_renewal_request());
    assert!(!node.take_renewal_request(), "taken once");
}

#[test]
fn a_renewal_that_finds_the_lease_revoked_asks_for_the_next_one_at_once() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let mine = lease("n1");
    node.renew(&mine).unwrap();
    assert!(
        !node.take_renewal_request(),
        "a healthy renewal asks for nothing"
    );
    let other = fleet.node();
    other.revoke_dead("n1", "en1");
    assert!(matches!(
        node.renew(&mine),
        Err(ClusterError::Revoked { .. })
    ));
    assert!(
        node.take_renewal_request(),
        "the revoked node renews again at the next tick"
    );
    assert!(node.take_revoked(), "and lets go of its shards, once");
    assert!(!node.take_revoked(), "taken once");
    node.renew(&mine).unwrap();
    assert!(!node.take_revoked(), "a healthy renewal marks nothing");
    assert!(!fleet.lease("n1").unwrap().revoked, "and is back");
}

#[test]
fn a_successful_renewal_answers_a_request() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let mine = lease("n1");
    node.renew(&mine).unwrap();
    node.request_renewal();
    node.renew(&mine).unwrap();
    assert!(
        !node.take_renewal_request(),
        "the renewal made was the one asked for"
    );
}

#[test]
fn a_renewal_after_the_lease_ran_out_marks_the_node_to_let_go() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let mine = lease("n1");
    node.renew(&mine).unwrap();
    assert!(!node.take_revoked());
    // Past the stamped lifetime with no revoke written.
    fleet.clock.advance(10 * 60 * 1000);
    node.renew(&mine).unwrap();
    assert!(node.take_revoked(), "a peer may hold its shards by now");
}
