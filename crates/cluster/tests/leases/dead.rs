//! Recording a verdict that a node is dead (docs/specs/lease-heartbeat
//! AC-5, AC-13): the lease is revoked first, the index second.

use std::sync::Arc;

use oss_blob::S3Op;
use oss_cluster::lease::DeadOutcome;
use oss_testkit::budget;

use crate::{Fleet, TTL, lease};

#[test]
fn an_unexpired_lease_is_revoked_then_the_node_leaves_the_index_in_four_requests() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    fleet.node().renew(&lease("n2")).unwrap();
    let watcher = fleet.node();
    let (gets, puts) = (fleet.count(S3Op::Get), fleet.count(S3Op::Put));
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Revoked);
    let (gets, puts) = (fleet.count(S3Op::Get) - gets, fleet.count(S3Op::Put) - puts);
    assert!(
        fleet.lease("n1").unwrap().revoked,
        "the lease is the evidence"
    );
    assert!(!fleet.lease("n2").unwrap().revoked);
    assert_eq!(fleet.index(), vec!["n2".to_owned()]);
    assert_eq!(fleet.count(S3Op::List), 0);
    budget::check(
        "lease.heartbeat.verdict.requests",
        gets + puts,
        &format!("{gets} GETs and {puts} PUTs"),
    );
}

#[test]
fn a_verdict_that_stopped_after_the_revoke_is_finished_by_the_next_caller() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let watcher = fleet.node();
    // The state a crash between the two writes leaves: revoked, still listed.
    fleet.clock.advance(TTL);
    assert!(watcher.revoke("n1", Some("en1")));
    assert_eq!(fleet.index(), vec!["n1".to_owned()]);
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Finished);
    assert!(fleet.index().is_empty());
    assert_eq!(
        watcher.revoke_dead("n1", "en1"),
        DeadOutcome::Finished,
        "again"
    );
}

#[test]
fn a_collected_lease_still_leaves_the_index_and_a_later_process_is_left_alone() {
    let fleet = Fleet::new();
    let watcher = fleet.node();
    assert_eq!(watcher.revoke_dead("gone", "e"), DeadOutcome::Absent);
    fleet.node().renew(&lease("n1")).unwrap();
    assert_eq!(
        watcher.revoke_dead("n1", "e-earlier"),
        DeadOutcome::Superseded
    );
    assert!(!fleet.lease("n1").unwrap().revoked);
    assert_eq!(
        fleet.index(),
        vec!["n1".to_owned()],
        "the re-enrolled node stays listed"
    );
}

#[test]
fn a_node_that_renewed_while_the_verdict_ran_is_not_revoked() {
    let fleet = Fleet::new();
    let owner = Arc::new(fleet.node());
    owner.renew(&lease("n1")).unwrap();
    let racing = crate::Racing::new(fleet.store.clone());
    let watcher = fleet.node_on(racing.clone());
    let renewing = Arc::clone(&owner);
    fleet.clock.advance(1_000);
    // Once: the node renews between the watcher's read and its swap, and
    // is quiet after, so only a re-read that notices the new expiry stops it.
    let mut renew_once = Some(renewing);
    racing.set(move |_| {
        if let Some(owner) = renew_once.take() {
            owner.renew(&lease("n1")).unwrap();
        }
    });
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Renewed);
    assert!(!fleet.lease("n1").unwrap().revoked);
    assert_eq!(fleet.index(), vec!["n1".to_owned()]);
}

#[test]
fn a_failing_store_or_an_id_that_cannot_be_a_key_records_nothing() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let watcher = fleet.node();
    assert_eq!(watcher.revoke_dead("a/b", "e"), DeadOutcome::Failed);
    fleet.store.fail_next(S3Op::Get, 100);
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Failed);
    fleet.store.fail_next(S3Op::Get, 0);
    assert!(!fleet.lease("n1").unwrap().revoked);
}

#[test]
fn a_revoked_lease_whose_index_step_fails_says_so_and_the_next_call_finishes_it() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let watcher = fleet.node();
    fleet.clock.advance(TTL);
    assert!(watcher.revoke("n1", Some("en1")));
    fleet.store.fail_next(S3Op::Put, 100);
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::IndexPending);
    assert_eq!(fleet.index(), vec!["n1".to_owned()], "still listed");
    fleet.store.fail_next(S3Op::Put, 0);
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Finished);
    assert!(fleet.index().is_empty());
}
