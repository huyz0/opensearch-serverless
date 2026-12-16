//! docs/specs/lease-heartbeat AC-5: a node that is told it was revoked, or
//! finds out, renews at its next tick and not at its next renewal.

use oss_blob::S3Op;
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

/// docs/specs/renewal-retry AC-1: a renewal the store failed is noted
/// as failing until one lands, so the node tries again before its period.
#[test]
fn a_renewal_the_store_failed_or_throttled_is_failing_until_one_lands() {
    let fleet = Fleet::new();
    let node = fleet.node();
    node.renew(&lease("n1")).unwrap();
    assert!(!node.renewal_failing());
    fleet.store.fail_next(S3Op::Put, 1);
    let err = node.renew(&lease("n1")).unwrap_err();
    assert!(matches!(err, ClusterError::Blob(_)), "{err}");
    assert!(node.renewal_failing(), "the lease did not land");
    fleet.store.throttle_next(S3Op::Put, 1);
    assert!(node.renew(&lease("n1")).is_err());
    assert!(node.renewal_failing(), "throttled, still not landed");
    node.renew(&lease("n1")).unwrap();
    assert!(!node.renewal_failing(), "landed");
}

/// A renewal that cannot land by trying again is not failing: another live
/// process holds the id.
#[test]
fn a_duplicate_lease_is_not_retried_early() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let mut clone = lease("n1");
    clone.ephemeral_id = "other".to_owned();
    clone.address = "elsewhere".to_owned();
    let other = fleet.node();
    let err = other.renew(&clone).unwrap_err();
    assert!(matches!(err, ClusterError::Duplicate { .. }), "{err}");
    assert!(!other.renewal_failing());
}

/// A first renewal whose lease landed but whose enrolment read failed is
/// not failing: the lease is in the store, and the enrolment is tried again
/// at the next renewal.
#[test]
fn a_renewal_that_landed_before_its_enrolment_failed_is_not_failing() {
    let fleet = Fleet::new();
    let node = fleet.node();
    fleet.store.fail_next(S3Op::Get, 1);
    assert!(node.renew(&lease("n1")).is_err());
    assert!(fleet.lease("n1").is_some(), "the lease landed");
    assert!(!node.renewal_failing());
}
