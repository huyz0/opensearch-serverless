//! Ported from `ReplicationTrackerTests` (the document-replication cases;
//! remote-store and segment-replication ones are not ported). Java's
//! threads waiting on `markAllocationIdAsInSync` become
//! [`InSync::Pending`] and the call that completes it. Every step checks
//! Java's `invariant()`.

// ARITH: test sequence numbers and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use oss_transport::stream::{Input, Output};

use super::*;
use crate::seqno::numbers::NO_OPS_PERFORMED;
use crate::seqno::routing::{CopyState, ShardCopy};

pub(super) fn ids(v: &[&str]) -> BTreeSet<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

/// A table with `primary` started and `initializing` replicas; nodes are
/// named after allocation ids.
pub(super) fn routing(primary: &str, initializing: &[&str]) -> ShardRoutingTable {
    let mut copies = vec![ShardCopy::started(primary, &node(primary), true)];
    copies.extend(
        initializing
            .iter()
            .map(|id| ShardCopy::initializing(id, &node(id), false)),
    );
    ShardRoutingTable {
        copies,
        unassigned: 0,
    }
}

pub(super) fn node(allocation_id: &str) -> String {
    format!("n-{allocation_id}")
}

/// `primary` started and relocating to `target`, with `others` replicas
/// initializing.
fn relocating(primary: &str, target: &str, others: &[&str]) -> ShardRoutingTable {
    let mut table = routing(primary, others);
    table.copies[0].state = CopyState::Relocating {
        target: target.into(),
    };
    table
        .copies
        .push(ShardCopy::initializing(target, &node(target), true));
    table
}

pub(super) fn tracker(allocation_id: &str) -> ReplicationTracker {
    ReplicationTracker::new(
        allocation_id,
        TrackerSettings::default(),
        1,
        UNASSIGNED_SEQ_NO,
    )
}

/// `ReplicationTracker.invariant`.
pub(super) fn check(t: &ReplicationTracker) {
    if !t.primary_mode {
        assert!(
            t.checkpoints
                .values()
                .all(|c| c.local_checkpoint == UNASSIGNED_SEQ_NO)
        );
        assert!(
            t.checkpoints
                .values()
                .all(|c| c.global_checkpoint == UNASSIGNED_SEQ_NO)
        );
    }
    assert!(!t.handoff_in_progress || t.primary_mode);
    assert!(!t.relocated || !t.primary_mode);
    if t.primary_mode {
        let own = t.checkpoints[&t.allocation_id];
        assert!(own.in_sync && own.tracked);
        assert_eq!(
            t.global_checkpoint,
            t.compute_global_checkpoint(t.global_checkpoint)
        );
        let min_in_sync = t
            .checkpoints
            .values()
            .filter(|c| c.in_sync && c.replicated && c.local_checkpoint != UNASSIGNED_SEQ_NO)
            .map(|c| c.local_checkpoint)
            .min();
        if let Some(min) = min_in_sync {
            assert!(t.global_checkpoint <= min, "{t:?}");
        }
    }
    assert!(!t.handoff_in_progress || t.pending_in_sync.is_empty());
    assert!(t.pending_in_sync.is_empty() || (t.primary_mode && !t.handoff_in_progress));
    assert_eq!(t.routing.is_none(), t.group.is_none());
    if let Some(group) = &t.group {
        // The cached group is what recomputing it gives.
        let mut fresh = t.clone();
        fresh.update_group();
        let recomputed = fresh.group.unwrap();
        assert_eq!(
            (
                &group.in_sync,
                &group.tracked,
                &group.unavailable_in_sync,
                &group.targets
            ),
            (
                &recomputed.in_sync,
                &recomputed.tracked,
                &recomputed.unavailable_in_sync,
                &recomputed.targets
            )
        );
    }
    if t.primary_mode {
        let routing = t.routing.as_ref().unwrap();
        let primary = routing.primary().unwrap();
        let target = routing.target_of(primary).map(|c| c.allocation_id.as_str());
        assert!(
            primary.allocation_id == t.allocation_id || target == Some(t.allocation_id.as_str())
        );
        if t.settings.soft_deletes
            && t.has_all_peer_recovery_retention_leases
            && t.created_missing_retention_leases
        {
            for copy in &routing.copies {
                let c = t.checkpoints[&copy.allocation_id];
                if c.tracked && c.replicated {
                    let lease = t
                        .retention_leases
                        .get(&leases::peer_recovery_retention_lease_id(&copy.node_id))
                        .unwrap();
                    assert_eq!(lease.source(), leases::PEER_RECOVERY_RETENTION_LEASE_SOURCE);
                }
            }
        }
    }
    if let Some(r) = &t.routing {
        for c in &r.copies {
            assert!(
                t.checkpoints.contains_key(&c.allocation_id),
                "{c:?} untracked"
            );
        }
    }
    for (id, c) in &t.checkpoints {
        assert!(!t.pending_in_sync.contains(id) || !c.in_sync);
        assert!(!c.in_sync || c.tracked);
    }
    assert!(
        t.pending_in_sync
            .iter()
            .all(|id| t.checkpoints.contains_key(id))
    );
}

/// A primary `p` with in-sync `active` copies (not in the table) and
/// `initializing` replicas.
fn primary(active: &[&str], initializing: &[&str]) -> ReplicationTracker {
    let mut t = tracker("p");
    let mut in_sync = ids(active);
    in_sync.insert("p".into());
    t.update_from_cluster_manager(1, &in_sync, routing("p", initializing));
    check(&t);
    t.activate_primary_mode(NO_OPS_PERFORMED, 0);
    check(&t);
    t
}

// testEmptyShards
#[test]
fn a_lone_primary_bounds_the_global_checkpoint() {
    let mut t = primary(&[], &[]);
    assert_eq!(t.global_checkpoint(), NO_OPS_PERFORMED);
    t.update_local_checkpoint("p", 5);
    assert_eq!(t.global_checkpoint(), 5);
    check(&t);
}

// testGlobalCheckpointUpdate
#[test]
fn the_global_checkpoint_is_the_least_in_sync_local_checkpoint() {
    let mut t = primary(&["a1", "a2"], &["i1"]);
    // An in-sync copy with no checkpoint yet holds it back.
    assert_eq!(t.global_checkpoint(), UNASSIGNED_SEQ_NO);
    t.update_local_checkpoint("p", 10);
    t.update_local_checkpoint("a1", 7);
    assert_eq!(t.global_checkpoint(), UNASSIGNED_SEQ_NO);
    t.update_local_checkpoint("a2", 9);
    assert_eq!(t.global_checkpoint(), 7);
    check(&t);
    // An initializing copy not in sync does not hold it.
    t.initiate_tracking("i1").unwrap();
    t.update_local_checkpoint("i1", 2);
    assert_eq!(t.global_checkpoint(), 7);
    // Once in sync (ahead of it) it does.
    t.update_local_checkpoint("a1", 8);
    assert_eq!(t.global_checkpoint(), 8);
    assert_eq!(
        t.mark_allocation_id_as_in_sync("i1", 9).unwrap(),
        InSync::Done
    );
    assert_eq!(t.global_checkpoint(), 8);
    t.update_local_checkpoint("a1", 20);
    t.update_local_checkpoint("a2", 20);
    t.update_local_checkpoint("p", 20);
    assert_eq!(t.global_checkpoint(), 9);
    // A lower report never moves a local checkpoint back.
    t.update_local_checkpoint("i1", 1);
    assert_eq!(t.checkpoint_state("i1").unwrap().local_checkpoint, 9);
    // An unknown copy's report is ignored.
    t.update_local_checkpoint("nope", 100);
    check(&t);
    assert_eq!(
        t.in_sync_global_checkpoints().keys().collect::<Vec<_>>(),
        ["a1", "a2", "i1", "p"]
    );
}

// testUpdateGlobalCheckpointOnReplica
#[test]
fn a_replica_only_moves_its_global_checkpoint_forward() {
    let mut t = tracker("r");
    assert!(t.update_global_checkpoint_on_replica(5));
    assert!(!t.update_global_checkpoint_on_replica(3));
    assert!(!t.update_global_checkpoint_on_replica(5));
    assert_eq!(t.global_checkpoint(), 5);
    assert!(!t.is_primary_mode());
}

// testMarkAllocationIdAsInSync, testWaitForAllocationIdToBeInSync
#[test]
fn a_copy_behind_the_global_checkpoint_waits_and_holds_it() {
    let mut t = primary(&[], &["i"]);
    t.update_local_checkpoint("p", 10);
    assert_eq!(t.global_checkpoint(), 10);
    t.initiate_tracking("i").unwrap();
    assert_eq!(
        t.mark_allocation_id_as_in_sync("i", 4).unwrap(),
        InSync::Pending
    );
    assert!(t.pending_in_sync() && t.is_pending_in_sync("i"));
    check(&t);
    // While it waits the global checkpoint holds.
    t.update_local_checkpoint("p", 15);
    assert_eq!(t.global_checkpoint(), 10);
    t.update_local_checkpoint("i", 9);
    assert!(t.is_pending_in_sync("i"));
    check(&t);
    assert!(t.update_local_checkpoint("i", 12));
    assert!(!t.pending_in_sync() && !t.is_pending_in_sync("i"));
    assert!(t.checkpoint_state("i").unwrap().in_sync);
    assert!(t.replication_group().unwrap().in_sync.contains("i"));
    assert_eq!(t.global_checkpoint(), 12);
    assert!(!t.update_local_checkpoint("i", 13), "already in sync");
    check(&t);
}

// testWaitForAllocationIdToBeInSyncCanBeInterrupted
#[test]
fn a_cancelled_wait_releases_the_global_checkpoint() {
    let mut t = primary(&[], &["i"]);
    t.update_local_checkpoint("p", 10);
    t.initiate_tracking("i").unwrap();
    assert_eq!(
        t.mark_allocation_id_as_in_sync("i", 1).unwrap(),
        InSync::Pending
    );
    t.update_local_checkpoint("p", 11);
    assert_eq!(t.global_checkpoint(), 10);
    t.cancel_in_sync("i");
    assert!(!t.pending_in_sync());
    assert!(!t.checkpoint_state("i").unwrap().in_sync);
    assert_eq!(t.global_checkpoint(), 11);
    t.cancel_in_sync("i");
    check(&t);
}

// testMissingActiveIdsPreventAdvance, testMissingInSyncIdsPreventAdvance
#[test]
fn an_in_sync_copy_that_never_reported_holds_the_global_checkpoint() {
    let mut t = primary(&["a"], &[]);
    t.update_local_checkpoint("p", 3);
    assert_eq!(t.global_checkpoint(), UNASSIGNED_SEQ_NO);
    t.update_local_checkpoint("a", 2);
    assert_eq!(t.global_checkpoint(), 2);
}

// testInSyncIdsAreIgnoredIfNotValidatedByClusterManager
#[test]
fn a_copy_marked_in_sync_but_unknown_to_the_cluster_manager_is_refused() {
    let mut t = primary(&[], &[]);
    let err = t.mark_allocation_id_as_in_sync("x", 1).unwrap_err();
    assert_eq!(err, TrackerError::Untracked("x".into()));
    assert!(err.to_string().contains("no local checkpoint tracking"));
    assert!(t.initiate_tracking("x").is_err());
    assert!(t.start_relocation_handoff("x").is_err());
}

// testInSyncIdsAreRemovedIfNotValidatedByClusterManager,
// testUpdateAllocationIdsFromClusterManager
#[test]
fn copies_the_cluster_manager_drops_are_forgotten() {
    let mut t = primary(&["a"], &["i", "j"]);
    t.update_local_checkpoint("p", 12);
    t.update_local_checkpoint("a", 10);
    assert_eq!(t.global_checkpoint(), 10);
    t.initiate_tracking("j").unwrap();
    assert_eq!(
        t.mark_allocation_id_as_in_sync("j", 0).unwrap(),
        InSync::Pending
    );
    t.update_local_checkpoint("a", 11);
    assert_eq!(t.global_checkpoint(), 10, "held by the pending copy");
    // Version 2 drops "a" and "j": the wait ends and "p" alone counts.
    t.update_from_cluster_manager(2, &ids(&["p"]), routing("p", &["i"]));
    assert!(t.checkpoint_state("a").is_none() && t.checkpoint_state("j").is_none());
    assert!(!t.pending_in_sync());
    assert_eq!(t.global_checkpoint(), 12);
    check(&t);
    // An older or equal version changes nothing.
    t.update_from_cluster_manager(2, &ids(&["p"]), routing("p", &[]));
    assert!(t.checkpoint_state("i").is_some());
    // A newer state that still lists a recovering copy keeps what the
    // primary knows of it; a new initializing copy starts untracked.
    t.initiate_tracking("i").unwrap();
    t.update_local_checkpoint("i", 3);
    t.update_from_cluster_manager(3, &ids(&["p"]), routing("p", &["i", "k"]));
    assert_eq!(
        t.checkpoint_state("i")
            .map(|c| (c.local_checkpoint, c.tracked)),
        Some((3, true))
    );
    assert_eq!(
        t.checkpoint_state("k").map(|c| (c.in_sync, c.tracked)),
        Some((false, false))
    );
    assert_eq!(t.global_checkpoint(), 12);
    let group = t.replication_group().unwrap();
    assert_eq!(group.targets, ["p", "i"]);
    assert!(group.unavailable_in_sync.is_empty());
    check(&t);
}

#[test]
fn a_replica_mirrors_the_cluster_manager_without_checkpoints() {
    let mut t = tracker("r");
    t.update_from_cluster_manager(4, &ids(&["p", "r", "gone"]), routing("p", &["i"]));
    assert_eq!(
        t.checkpoint_state("i"),
        Some(CheckpointState::new(false, false))
    );
    assert_eq!(
        t.checkpoint_state("r"),
        Some(CheckpointState::new(true, true))
    );
    let group = t.replication_group().unwrap();
    assert_eq!(group.version, 0);
    assert_eq!(group.unavailable_in_sync, ids(&["gone", "r"]));
    t.update_from_cluster_manager(5, &ids(&["p", "r"]), routing("p", &[]));
    assert!(t.checkpoint_state("gone").is_none());
    assert_eq!(t.replication_group().unwrap().version, 1);
    check(&t);
}

// The preconditions Java asserts in markAllocationIdAsInSync
#[test]
fn marking_in_sync_is_refused_off_a_primary_or_for_the_wrong_copy() {
    let mut replica = tracker("r");
    replica.update_from_cluster_manager(1, &ids(&["p", "r"]), routing("p", &["i"]));
    assert!(matches!(
        replica.mark_allocation_id_as_in_sync("i", 0),
        Err(TrackerError::Refused(_))
    ));
    let mut t = primary(&["a"], &["i"]);
    t.update_local_checkpoint("p", 5);
    t.update_local_checkpoint("a", 5);
    // Untracked.
    assert!(matches!(
        t.mark_allocation_id_as_in_sync("i", 9),
        Err(TrackerError::Refused(_))
    ));
    // In sync already, from a recovery that failed after marking it: marked
    // again, as Java's `markAllocationIdAsInSync` allows, at the newer
    // checkpoint.
    assert_eq!(
        t.mark_allocation_id_as_in_sync("a", 9).unwrap(),
        InSync::Done
    );
    assert_eq!(t.checkpoint_state("a").unwrap().local_checkpoint, 9);
    // Pending, then asked again.
    t.initiate_tracking("i").unwrap();
    assert_eq!(
        t.mark_allocation_id_as_in_sync("i", 0).unwrap(),
        InSync::Pending
    );
    let err = t.mark_allocation_id_as_in_sync("i", 0).unwrap_err();
    assert!(err.to_string().contains("not waiting"), "{err}");
    t.cancel_in_sync("i");
    // During a handoff.
    t.start_relocation_handoff("i").unwrap();
    assert!(matches!(
        t.mark_allocation_id_as_in_sync("i", 9),
        Err(TrackerError::Refused(_))
    ));
    check(&t);
}

#[test]
fn a_primary_with_no_in_sync_copy_keeps_its_global_checkpoint() {
    let mut t = tracker("p");
    t.activate_primary_mode(NO_OPS_PERFORMED, 0);
    assert_eq!(t.global_checkpoint(), UNASSIGNED_SEQ_NO);
}

#[test]
fn checkpoint_states_round_trip_the_wire() {
    let c = CheckpointState {
        local_checkpoint: -2,
        global_checkpoint: 77,
        in_sync: true,
        tracked: false,
        replicated: true,
    };
    let mut buf = Vec::new();
    c.write(&mut Output::new(&mut buf, 64)).unwrap();
    assert_eq!(buf, [3, 154, 1, 1, 0, 1]);
    assert_eq!(CheckpointState::read(&mut Input::new(&buf)).unwrap(), c);
}

#[test]
fn a_replica_ignores_local_checkpoints_and_keeps_its_global_one() {
    let mut t = tracker("r");
    t.update_global_checkpoint_on_replica(5);
    t.update_from_cluster_manager(1, &ids(&["p", "r"]), routing("p", &[]));
    t.update_local_checkpoint("r", 9);
    assert_eq!(
        t.checkpoint_state("r").unwrap().local_checkpoint,
        UNASSIGNED_SEQ_NO
    );
    t.update_from_cluster_manager(2, &ids(&[]), ShardRoutingTable::default());
    assert_eq!(t.global_checkpoint(), 5);
    check(&t);
}

#[path = "replication_handoff_tests.rs"]
mod handoff;
