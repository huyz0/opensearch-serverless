//! Ported from `ReplicationTrackerRetentionLeaseTests`,
//! `PeerRecoveryRetentionLeaseExpiryTests` and
//! `ReplicationTrackerTests.testPeerRecoveryRetentionLeaseCreationAndRenewal`
//! (lease persistence to a state file is not ported yet).

// ARITH: test times and sequence numbers are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use crate::seqno::numbers::NO_OPS_PERFORMED;
use crate::seqno::numbers::UNASSIGNED_SEQ_NO;
use crate::seqno::replication::InSync;
use crate::seqno::replication::TrackerSettings;
use crate::seqno::replication::tests::{check, ids, node, routing, tracker};
use crate::seqno::routing::{ShardCopy, ShardRoutingTable};

const HOUR: i64 = 60 * 60 * 1000;
const PERIOD: i64 = 12 * HOUR;

fn commit() -> SafeCommitInfo {
    SafeCommitInfo {
        local_checkpoint: 100,
        doc_count: 95,
    }
}

/// A primary `p` alone, at time 0.
fn lone_primary() -> ReplicationTracker {
    let mut t = tracker("p");
    t.update_from_cluster_manager(1, &ids(&["p"]), routing("p", &[]));
    t.activate_primary_mode(NO_OPS_PERFORMED, 0);
    check(&t);
    t
}

fn lease_ids(t: &ReplicationTracker) -> Vec<&str> {
    let mut v: Vec<&str> = t
        .retention_leases()
        .leases()
        .iter()
        .map(|l| l.id())
        .collect();
    v.sort_unstable();
    v
}

// testAddOrRenewRetentionLease, testAddRetentionLeaseCausesRetentionLeaseSync
#[test]
fn adding_and_renewing_bumps_the_version_and_add_returns_the_set_to_sync() {
    let mut t = lone_primary();
    let base = t.retention_leases().version();
    let (lease, synced) = t.add_retention_lease("ccr", 5, "ccr", 10).unwrap();
    assert_eq!((lease.retaining_seq_no(), lease.timestamp()), (5, 10));
    assert_eq!(&synced, t.retention_leases());
    assert_eq!(synced.version(), base + 1);
    assert_eq!(synced.primary_term(), 1);
    let renewed = t.renew_retention_lease("ccr", 9, "ccr", 20).unwrap();
    assert_eq!((renewed.retaining_seq_no(), renewed.timestamp()), (9, 20));
    assert_eq!(t.retention_leases().version(), base + 2);
    // The renewed lease moves last, as Java's stream concat puts it.
    assert_eq!(t.retention_leases().leases().last().unwrap().id(), "ccr");
    // Renewing to the same number is allowed.
    t.renew_retention_lease("ccr", 9, "ccr", 30).unwrap();
}

// testAddDuplicateRetentionLease, testRenewNotFoundRetentionLease,
// testRemoveNotFound, testRenewLeaseWithLowerRetainingSequenceNumber
#[test]
fn duplicates_unknown_ids_and_backwards_renewals_are_refused() {
    let mut t = lone_primary();
    t.add_retention_lease("a", 5, "s", 0).unwrap();
    let version = t.retention_leases().version();
    assert_eq!(
        t.add_retention_lease("a", 6, "s", 0).unwrap_err(),
        TrackerError::LeaseExists("a".into())
    );
    assert_eq!(
        t.renew_retention_lease("b", 6, "s", 0).unwrap_err(),
        TrackerError::LeaseNotFound("b".into())
    );
    assert_eq!(
        t.remove_retention_lease("b").unwrap_err(),
        TrackerError::LeaseNotFound("b".into())
    );
    let err = t.renew_retention_lease("a", 4, "s", 0).unwrap_err();
    assert!(matches!(err, TrackerError::LeaseBackwards(_)));
    assert!(
        err.to_string().contains("higher sequence number [5]"),
        "{err}"
    );
    assert!(matches!(
        t.add_retention_lease("c", -1, "s", 0),
        Err(TrackerError::BadLease(_))
    ));
    assert!(matches!(
        t.renew_retention_lease("a", 7, "", 0),
        Err(TrackerError::BadLease(_))
    ));
    assert_eq!(t.retention_leases().version(), version, "nothing changed");
    for e in [
        TrackerError::LeaseExists("x".into()),
        TrackerError::LeaseNotFound("x".into()),
    ] {
        assert!(e.to_string().contains("[x]"));
    }
}

// testRemoveRetentionLease, testRemoveRetentionLeaseCausesRetentionLeaseSync
#[test]
fn removing_returns_the_set_to_sync() {
    let mut t = lone_primary();
    t.add_retention_lease("a", 1, "s", 0).unwrap();
    t.add_retention_lease("b", 1, "s", 0).unwrap();
    let synced = t.remove_retention_lease("a").unwrap();
    assert!(!synced.contains("a") && synced.contains("b"));
    assert_eq!(&synced, t.retention_leases());
}

// testCloneRetentionLease, testCloneNonexistentRetentionLease,
// testCloneDuplicateRetentionLease
#[test]
fn cloning_copies_the_retained_number_and_source() {
    let mut t = lone_primary();
    t.add_retention_lease("a", 7, "src", 0).unwrap();
    let (clone, synced) = t.clone_retention_lease("a", "b", 50).unwrap();
    assert_eq!(
        (clone.retaining_seq_no(), clone.source(), clone.timestamp()),
        (7, "src", 50)
    );
    assert!(synced.contains("b"));
    assert_eq!(
        t.clone_retention_lease("x", "c", 0).unwrap_err(),
        TrackerError::LeaseNotFound("x".into())
    );
    assert_eq!(
        t.clone_retention_lease("a", "b", 0).unwrap_err(),
        TrackerError::LeaseExists("b".into())
    );
}

// testExpirationOnPrimary
#[test]
fn a_primary_expires_leases_past_the_period() {
    let mut t = lone_primary();
    t.add_retention_lease("a", 1, "s", 0).unwrap();
    assert_eq!(t.expire_retention_leases(PERIOD, commit()), None);
    t.add_retention_lease("b", 1, "s", PERIOD).unwrap();
    let synced = t.expire_retention_leases(PERIOD + 1, commit()).unwrap();
    assert!(!synced.contains("a") && synced.contains("b"));
    // The primary's own peer-recovery lease is a current copy's.
    assert!(synced.contains(&peer_recovery_retention_lease_id(&node("p"))));
}

#[test]
fn a_shorter_period_set_later_expires_sooner() {
    let mut t = lone_primary();
    t.add_retention_lease("a", 1, "s", 0).unwrap();
    assert_eq!(t.expire_retention_leases(10, commit()), None);
    t.update_settings(TrackerSettings {
        retention_lease_millis: 5,
        ..TrackerSettings::default()
    });
    let synced = t.expire_retention_leases(10, commit()).unwrap();
    assert!(!synced.contains("a"));
}

// testExpirationOnReplica, testReplicaIgnoresOlderRetentionLeasesVersion
#[test]
fn a_replica_applies_only_superseding_sets() {
    let mut t = tracker("r");
    let set = |term, version| {
        RetentionLeases::new(
            term,
            version,
            vec![RetentionLease::new("a", version, 0, "s").unwrap()],
        )
        .unwrap()
    };
    t.update_retention_leases_on_replica(set(2, 3));
    assert_eq!(t.retention_leases(), &set(2, 3));
    t.update_retention_leases_on_replica(set(2, 2));
    t.update_retention_leases_on_replica(set(1, 9));
    assert_eq!(t.retention_leases(), &set(2, 3));
    t.update_retention_leases_on_replica(set(3, 0));
    assert_eq!(t.retention_leases(), &set(3, 0));
}

/// `PeerRecoveryRetentionLeaseExpiryTests.setUpReplicationTracker`: a
/// primary and an initializing, in-sync replica holding its lease.
fn primary_with_replica() -> ReplicationTracker {
    let mut t = lone_primary();
    t.update_from_cluster_manager(2, &ids(&["p"]), routing("p", &["r"]));
    t.add_peer_recovery_retention_lease(&node("r"), NO_OPS_PERFORMED, 0)
        .unwrap();
    t.initiate_tracking("r").unwrap();
    assert_eq!(
        t.mark_allocation_id_as_in_sync("r", NO_OPS_PERFORMED)
            .unwrap(),
        InSync::Done
    );
    check(&t);
    t
}

fn start_replica(t: &mut ReplicationTracker) {
    t.update_from_cluster_manager(
        3,
        &ids(&["p", "r"]),
        ShardRoutingTable {
            copies: vec![
                ShardCopy::started("p", &node("p"), true),
                ShardCopy::started("r", &node("r"), false),
            ],
            unassigned: 0,
        },
    );
}

#[test]
fn leases_of_assigned_copies_never_expire() {
    for started in [false, true] {
        let mut t = primary_with_replica();
        if started {
            start_replica(&mut t);
        }
        assert_eq!(t.expire_retention_leases(i64::MAX, commit()), None);
        assert_eq!(
            lease_ids(&t),
            [
                peer_recovery_retention_lease_id(&node("p")),
                peer_recovery_retention_lease_id(&node("r"))
            ]
        );
    }
}

#[test]
fn a_gone_copys_lease_waits_for_the_period_while_copies_start() {
    let mut t = primary_with_replica();
    t.add_peer_recovery_retention_lease("gone", 200, 0).unwrap();
    assert_eq!(t.expire_retention_leases(PERIOD, commit()), None);
    let synced = t.expire_retention_leases(PERIOD + 1, commit()).unwrap();
    assert!(!synced.contains(&peer_recovery_retention_lease_id("gone")));
}

#[test]
fn a_gone_copys_lease_expires_at_once_when_every_copy_started() {
    let mut t = primary_with_replica();
    t.add_peer_recovery_retention_lease("gone", 200, 0).unwrap();
    start_replica(&mut t);
    let synced = t.expire_retention_leases(0, commit()).unwrap();
    assert_eq!(synced.leases().len(), 2);
}

#[test]
fn a_gone_copys_lease_retaining_too_much_history_expires_at_once() {
    let mut t = primary_with_replica();
    // The safe commit at 100 holds 95 docs: copying files beats replaying
    // from before 100 + 1 - ceil(9.5) = 91.
    t.add_peer_recovery_retention_lease("near", 90, 0).unwrap();
    t.add_peer_recovery_retention_lease("far", 89, 0).unwrap();
    let synced = t.expire_retention_leases(0, commit()).unwrap();
    assert!(synced.contains(&peer_recovery_retention_lease_id("near")));
    assert!(!synced.contains(&peer_recovery_retention_lease_id("far")));
}

// testPeerRecoveryRetentionLeaseCreationAndRenewal
#[test]
fn peer_recovery_leases_are_created_for_the_sole_primary_and_renewed() {
    let mut t = tracker("p");
    let stale = RetentionLease::new(
        &peer_recovery_retention_lease_id("old"),
        0,
        0,
        PEER_RECOVERY_RETENTION_LEASE_SOURCE,
    )
    .unwrap();
    let replica = RetentionLease::new(
        &peer_recovery_retention_lease_id(&node("i")),
        0,
        0,
        PEER_RECOVERY_RETENTION_LEASE_SOURCE,
    )
    .unwrap();
    t.update_retention_leases_on_replica(RetentionLeases::new(1, 5, vec![stale, replica]).unwrap());
    t.update_from_cluster_manager(1, &ids(&["p"]), routing("p", &["i"]));
    t.activate_primary_mode(NO_OPS_PERFORMED, 0);
    let own = peer_recovery_retention_lease_id(&node("p"));
    assert!(t.retention_leases().contains(&own));
    let mut now = 0;
    while now < 2 * PERIOD {
        now += PERIOD / 3;
        t.renew_peer_recovery_retention_leases(now);
        t.expire_retention_leases(now, commit());
        assert!(
            t.retention_leases()
                .contains(&peer_recovery_retention_lease_id(&node("i")))
        );
    }
    assert_eq!(
        t.peer_recovery_retention_leases().len(),
        2,
        "the stale one expired"
    );
    t.initiate_tracking("i").unwrap();
    t.mark_allocation_id_as_in_sync("i", NO_OPS_PERFORMED)
        .unwrap();
    t.update_local_checkpoint("p", 40);
    t.update_local_checkpoint("i", 40);
    t.update_global_checkpoint_for_shard("p", 40);
    t.update_global_checkpoint_for_shard("i", 30);
    t.update_global_checkpoint_for_shard("i", 20);
    while now < 4 * PERIOD {
        now += PERIOD / 3;
        t.renew_peer_recovery_retention_leases(now);
        assert_eq!(t.expire_retention_leases(now, commit()), None);
        let oldest = t
            .retention_leases()
            .leases()
            .iter()
            .map(|l| l.timestamp())
            .min();
        assert!(oldest.unwrap() >= now - PERIOD / 2);
    }
    // Renewed up to each copy's global checkpoint.
    let retained = |n: &str| {
        t.retention_leases()
            .get(&peer_recovery_retention_lease_id(&node(n)))
            .unwrap()
            .retaining_seq_no()
    };
    assert_eq!((retained("p"), retained("i")), (41, 31));
    check(&t);
}

#[test]
fn a_renewal_waits_until_a_lease_is_half_expired_or_behind() {
    let mut t = lone_primary();
    let id = peer_recovery_retention_lease_id(&node("p"));
    let version = t.retention_leases().version();
    t.renew_peer_recovery_retention_leases(PERIOD / 2 - 1);
    assert_eq!(t.retention_leases().version(), version);
    t.renew_peer_recovery_retention_leases(PERIOD / 2);
    assert_eq!(
        t.retention_leases().get(&id).unwrap().timestamp(),
        PERIOD / 2
    );
    // A lease not ahead of its copy's global checkpoint is renewed at once.
    t.update_global_checkpoint_for_shard("p", 0);
    t.renew_peer_recovery_retention_leases(PERIOD / 2 + 1);
    assert_eq!(t.retention_leases().get(&id).unwrap().retaining_seq_no(), 1);
    // A replica neither renews nor expires, routing or not.
    let mut r = tracker("r");
    r.renew_peer_recovery_retention_leases(PERIOD);
    r.update_from_cluster_manager(1, &ids(&["p", "r"]), routing("p", &[]));
    r.update_retention_leases_on_replica(
        RetentionLeases::new(1, 1, vec![RetentionLease::new("x", 0, 0, "s").unwrap()]).unwrap(),
    );
    r.renew_peer_recovery_retention_leases(PERIOD);
    assert_eq!(r.expire_retention_leases(10 * PERIOD, commit()), None);
    assert_eq!(r.retention_leases().version(), 1);
}

#[test]
fn missing_peer_recovery_leases_are_created_for_tracked_copies() {
    let mut t = tracker("p");
    // "i" is in sync, so tracked: the primary is not alone, and gets no
    // lease on activation. "u" is not tracked and gets none either.
    t.update_from_cluster_manager(1, &ids(&["p", "i"]), routing("p", &["i", "u"]));
    t.reset_has_all_peer_recovery_retention_leases();
    t.activate_primary_mode(NO_OPS_PERFORMED, 0);
    assert!(t.peer_recovery_retention_leases().is_empty());
    assert!(!t.has_all_peer_recovery_retention_leases());
    t.update_global_checkpoint_for_shard("i", 4);
    let MissingLeases::Sync(Some(synced)) =
        t.create_missing_peer_recovery_retention_leases(9).unwrap()
    else {
        panic!("leases expected")
    };
    assert_eq!(synced.leases().len(), 2, "the primary and the tracked copy");
    assert_eq!(
        synced
            .get(&peer_recovery_retention_lease_id(&node("i")))
            .unwrap()
            .retaining_seq_no(),
        5
    );
    assert!(!t.created_missing_retention_leases());
    t.on_missing_peer_recovery_retention_leases_created();
    assert!(t.has_all_peer_recovery_retention_leases() && t.created_missing_retention_leases());
    assert_eq!(
        t.create_missing_peer_recovery_retention_leases(9).unwrap(),
        MissingLeases::None
    );
    // Nothing missing: a sync of nothing.
    t.reset_has_all_peer_recovery_retention_leases();
    assert_eq!(
        t.create_missing_peer_recovery_retention_leases(9).unwrap(),
        MissingLeases::Sync(None)
    );
}

#[test]
fn a_returning_primary_with_every_lease_learns_it_has_them_all() {
    let mut t = tracker("p");
    let leases = ["p", "i"]
        .iter()
        .map(|n| {
            RetentionLease::new(
                &peer_recovery_retention_lease_id(&node(n)),
                0,
                0,
                PEER_RECOVERY_RETENTION_LEASE_SOURCE,
            )
            .unwrap()
        })
        .collect();
    t.update_retention_leases_on_replica(RetentionLeases::new(1, 1, leases).unwrap());
    t.reset_has_all_peer_recovery_retention_leases();
    t.update_from_cluster_manager(1, &ids(&["p"]), routing("p", &["i"]));
    t.activate_primary_mode(NO_OPS_PERFORMED, 0);
    assert!(t.has_all_peer_recovery_retention_leases());
}

#[test]
fn the_local_lease_clones_to_a_new_copys_node() {
    let mut t = lone_primary();
    let (lease, _) = t
        .clone_local_peer_recovery_retention_lease("n9", 3)
        .unwrap();
    assert_eq!(lease.id(), peer_recovery_retention_lease_id("n9"));
    assert_eq!(lease.retaining_seq_no(), 0);
    t.remove_peer_recovery_retention_lease("n9").unwrap();
    assert!(t.remove_peer_recovery_retention_lease("n9").is_err());
}

#[test]
fn a_returning_primary_lacks_a_lease_only_for_a_tracked_copy() {
    for tracked in [false, true] {
        let mut t = tracker("p");
        let own = RetentionLease::new(
            &peer_recovery_retention_lease_id(&node("p")),
            0,
            0,
            PEER_RECOVERY_RETENTION_LEASE_SOURCE,
        )
        .unwrap();
        t.update_retention_leases_on_replica(RetentionLeases::new(1, 1, vec![own]).unwrap());
        t.reset_has_all_peer_recovery_retention_leases();
        let in_sync: &[&str] = if tracked { &["p", "i"] } else { &["p"] };
        t.update_from_cluster_manager(1, &ids(in_sync), routing("p", &["i"]));
        t.activate_primary_mode(NO_OPS_PERFORMED, 0);
        assert_eq!(t.has_all_peer_recovery_retention_leases(), !tracked);
    }
}

#[test]
fn a_new_primary_writes_its_leases_under_its_term() {
    let mut t = ReplicationTracker::new("p", TrackerSettings::default(), 3, UNASSIGNED_SEQ_NO);
    t.update_retention_leases_on_replica(RetentionLeases::new(2, 9, vec![]).unwrap());
    t.update_from_cluster_manager(1, &ids(&["p"]), routing("p", &[]));
    t.activate_primary_mode(NO_OPS_PERFORMED, 0);
    let (_, synced) = t.add_retention_lease("a", 0, "s", 0).unwrap();
    assert_eq!(synced.primary_term(), 3);
    // A replica holding the old term's later version still takes it.
    let mut r = tracker("r");
    r.update_retention_leases_on_replica(RetentionLeases::new(2, 50, vec![]).unwrap());
    r.update_retention_leases_on_replica(synced.clone());
    assert_eq!(r.retention_leases(), &synced);
}

#[test]
fn renewal_leaves_a_relocation_targets_lease_alone() {
    let mut t = lone_primary();
    let mut table = routing("p", &[]);
    table.copies[0].state = crate::seqno::routing::CopyState::Relocating { target: "t".into() };
    table
        .copies
        .push(ShardCopy::initializing("t", &node("t"), true));
    t.update_from_cluster_manager(2, &ids(&["p"]), table);
    t.add_peer_recovery_retention_lease(&node("t"), NO_OPS_PERFORMED, 0)
        .unwrap();
    t.initiate_tracking("t").unwrap();
    let target = peer_recovery_retention_lease_id(&node("t"));
    t.renew_peer_recovery_retention_leases(PERIOD);
    assert_eq!(t.retention_leases().get(&target).unwrap().timestamp(), 0);
    assert_eq!(
        t.retention_leases()
            .get(&peer_recovery_retention_lease_id(&node("p")))
            .unwrap()
            .timestamp(),
        PERIOD
    );
    check(&t);
}
