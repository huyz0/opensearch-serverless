//! Recording a verdict that a node is dead (docs/specs/lease-heartbeat
//! AC-5, AC-13): the lease is revoked first, the index second.

use std::sync::Arc;

use oss_blob::S3Op;
use oss_cluster::lease::DeadOutcome;
use oss_testkit::budget;

use crate::leases::{Fleet, TTL, lease};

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
    let racing = crate::leases::Racing::new(fleet.store.clone());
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

/// docs/specs/zone-loss-takeover Z5: the node that recorded a verdict sees
/// the lease revoked in its own view at once rather than at its next
/// refresh; other leases, and another process of the node, are left alone.
#[test]
fn the_verdict_takers_own_view_holds_the_revoke_at_once() {
    use oss_blob::BlobStore;
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    fleet.node().renew(&lease("n2")).unwrap();
    fleet.node().renew(&lease("n3")).unwrap();
    let watcher = fleet.node();
    watcher.refresh().unwrap();
    let revoked = |id: &str| {
        watcher
            .current()
            .iter()
            .find(|l| l.node_id == id)
            .map(|l| l.revoked)
    };
    assert_eq!(revoked("n1"), Some(false));
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Revoked);
    assert_eq!(revoked("n1"), Some(true));
    assert_eq!(revoked("n2"), Some(false));
    // A lease gone from the store (`Absent`) marks only the process asked
    // about: the view's lease of another process of that node stays live.
    let (generation, _) = fleet.read("cluster/members/lease-n3").unwrap();
    let key = format!("{}cluster/members/lease-n3", crate::leases::BASE);
    assert!(fleet.store.delete_register(&key, generation).unwrap());
    assert_eq!(watcher.revoke_dead("n3", "other"), DeadOutcome::Absent);
    assert_eq!(revoked("n3"), Some(false), "another process is left alone");
    assert_eq!(watcher.revoke_dead("n3", "en3"), DeadOutcome::Absent);
    assert_eq!(revoked("n3"), Some(true));
}

// docs/specs/zone-loss-takeover AC-36
#[test]
fn a_verdict_on_a_node_whose_lease_names_log_epochs_keeps_it_listed_for_the_reapers() {
    let fleet = Fleet::new();
    let mut writer = lease("n1");
    writer.quorum_log = true;
    fleet.node().renew(&writer).unwrap();
    fleet.node().renew(&lease("n2")).unwrap();
    let watcher = fleet.node();
    let (gets, puts) = (fleet.count(S3Op::Get), fleet.count(S3Op::Put));
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Revoked);
    let (gets, puts) = (fleet.count(S3Op::Get) - gets, fleet.count(S3Op::Put) - puts);
    budget::check(
        "lease.heartbeat.verdict.epochs.requests",
        gets + puts,
        &format!("{gets} GETs and {puts} PUTs"),
    );
    assert!(
        fleet.lease("n1").unwrap().revoked,
        "the lease is the evidence"
    );
    assert_eq!(
        fleet.index(),
        vec!["n1".to_owned(), "n2".to_owned()],
        "a successor finds its log through the index"
    );
    let seen = fleet.node().refresh().unwrap();
    assert_eq!(
        seen.dead_with_epochs
            .iter()
            .map(|l| l.node_id.as_str())
            .collect::<Vec<_>>(),
        ["n1"],
        "the next refresh holds it as dead with epochs"
    );
    assert_eq!(
        watcher.revoke_dead("n1", "en1"),
        DeadOutcome::Finished,
        "again: nothing more to do"
    );
    assert_eq!(fleet.index().len(), 2);
}

// docs/specs/zone-loss-takeover AC-36
#[test]
fn a_dead_writer_left_listed_is_read_again_by_the_verdict_taker_and_a_peer_told_of_it() {
    let fleet = Fleet::new();
    let mut writer = lease("n1");
    writer.quorum_log = true;
    fleet.node().renew(&writer).unwrap();
    fleet.node().renew(&lease("n2")).unwrap();
    let (watcher, peer) = (fleet.node(), fleet.node());
    watcher.refresh().unwrap();
    peer.refresh().unwrap();
    // The lease is far from run down: a refresh keeps the copy it holds.
    assert_eq!(watcher.revoke_dead("n1", "en1"), DeadOutcome::Revoked);
    peer.forget_held_copy("en1");
    for node in [&watcher, &peer] {
        let seen = node.refresh().unwrap();
        assert!(
            !seen.live.iter().any(|l| l.node_id == "n1"),
            "a revoked writer is not live"
        );
        assert_eq!(
            seen.dead_with_epochs
                .iter()
                .map(|l| l.node_id.as_str())
                .collect::<Vec<_>>(),
            ["n1"]
        );
    }
}
