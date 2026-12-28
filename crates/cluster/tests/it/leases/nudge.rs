//! docs/specs/lease-heartbeat AC-5: a node that is told it was revoked, or
//! finds out, renews at its next tick and not at its next renewal.

use oss_blob::S3Op;
use oss_cluster::ClusterError;

use crate::leases::{Fleet, lease};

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

/// Writes `id`'s lease again with `edit` applied, as a write that landed
/// without this test's node knowing.
fn landed_underneath(fleet: &Fleet, id: &str, edit: impl FnOnce(&mut oss_format::NodeLease)) {
    use oss_blob::BlobStore;
    let key = format!("{}cluster/members/lease-{id}", crate::leases::BASE);
    let (generation, bytes) = fleet.read(&format!("cluster/members/lease-{id}")).unwrap();
    let mut held = oss_format::NodeLease::parse(&bytes).unwrap();
    edit(&mut held);
    let mut buf = vec![0u8; 4096];
    let n = held.write(&mut buf).unwrap();
    fleet
        .store
        .swap_register(&key, generation, &buf[..n])
        .unwrap();
}

/// docs/specs/renewal-lost-answer AC-1: a renewal of this process's that
/// landed with its answer lost leaves the next renewal conflicting on its
/// own live copy; the node keeps its shards.
#[test]
fn a_renewal_whose_answer_was_lost_does_not_mark_the_node_to_let_go() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let mine = lease("n1");
    node.renew(&mine).unwrap();
    fleet.clock.advance(5_000);
    // The lost renewal: landed at +5 s, its answer never came back.
    let now = fleet.clock.now();
    landed_underneath(&fleet, "n1", |held| {
        held.expires_at_millis = now + crate::leases::TTL;
    });
    fleet.clock.advance(5_000);
    node.renew(&mine).unwrap();
    assert!(!node.take_revoked(), "its own live copy: nothing to let go");
    assert_eq!(fleet.lease("n1").unwrap().ephemeral_id, "en1");
    assert!(node.is_enrolled());
    // The next renewal swaps as usual.
    fleet.clock.advance(5_000);
    node.renew(&mine).unwrap();
    assert!(!node.take_revoked());
}

/// docs/specs/renewal-lost-answer AC-2: a moved register holding another
/// process's lease, or this process's revoked one, still marks the node.
#[test]
fn a_register_moved_by_another_process_or_a_revoke_still_marks_the_node() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let mine = lease("n1");
    node.renew(&mine).unwrap();
    landed_underneath(&fleet, "n1", |held| {
        held.ephemeral_id = "other".to_owned();
        held.address = "elsewhere".to_owned();
        held.expires_at_millis = 0;
    });
    node.renew(&mine).unwrap();
    assert!(node.take_revoked(), "another process wrote it");
    node.renew(&mine).unwrap();
    assert!(!node.take_revoked());
    landed_underneath(&fleet, "n1", |held| held.revoked = true);
    assert!(node.renew(&mine).is_err(), "revoked");
    assert!(node.take_revoked(), "a revoke under it");
}

/// docs/specs/renewal-lost-answer AC-2: another process at the same
/// address (a restart on the same id and port) or this process's own copy
/// past its expiry still marks the node.
#[test]
fn a_live_copy_of_another_process_or_an_expired_own_copy_still_marks_the_node() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let mine = lease("n1");
    node.renew(&mine).unwrap();
    let now = fleet.clock.now();
    landed_underneath(&fleet, "n1", |held| {
        held.ephemeral_id = "restarted".to_owned();
        held.expires_at_millis = now + crate::leases::TTL;
    });
    node.renew(&mine).unwrap();
    assert!(
        node.take_revoked(),
        "a restart at the same address wrote it"
    );
    landed_underneath(&fleet, "n1", |held| held.expires_at_millis = now - 1);
    node.renew(&mine).unwrap();
    assert!(node.take_revoked(), "its own copy, but expired");
}

/// docs/specs/renewal-lost-answer AC-2: a lost renewal followed by a lapse
/// still marks the node: the lapse is checked first.
#[test]
fn a_lost_renewal_then_a_lapse_still_marks_the_node() {
    let fleet = Fleet::new();
    let node = fleet.node();
    let mine = lease("n1");
    node.renew(&mine).unwrap();
    fleet.clock.advance(5_000);
    let now = fleet.clock.now();
    landed_underneath(&fleet, "n1", |held| {
        held.expires_at_millis = now + crate::leases::TTL;
    });
    // Past the last answered renewal's lifetime; the lost copy still runs.
    fleet.clock.advance(crate::leases::TTL);
    node.renew(&mine).unwrap();
    assert!(node.take_revoked(), "a peer may hold its shards by now");
}
