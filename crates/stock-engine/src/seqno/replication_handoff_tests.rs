//! Ported from `ReplicationTrackerTests.testPrimaryContextHandoff`: a
//! relocating primary hands its checkpoints to the target, plus copies a
//! Java primary context marks as not replicated by documents.

// ARITH: test sequence numbers are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use super::*;

// testPrimaryContextHandoff
#[test]
fn a_relocation_hands_the_checkpoints_to_the_target() {
    let mut source = tracker("p");
    source.update_from_cluster_manager(1, &ids(&["p", "a"]), relocating("p", "t", &[]));
    source.activate_primary_mode(NO_OPS_PERFORMED, 0);
    source.update_local_checkpoint("p", 8);
    source.update_local_checkpoint("a", 6);
    source.initiate_tracking("t").unwrap();
    assert_eq!(
        source.mark_allocation_id_as_in_sync("t", 7).unwrap(),
        InSync::Done
    );
    assert_eq!(source.global_checkpoint(), 6);
    assert_eq!(source.replication_group().unwrap().targets, ["p", "t"]);
    check(&source);
    let mut target = tracker("t");
    target.update_from_cluster_manager(1, &ids(&["p", "a"]), relocating("p", "t", &[]));
    let context = source.start_relocation_handoff("t").unwrap();
    assert!(source.is_handoff_in_progress());
    check(&source);
    source.abort_relocation_handoff();
    assert!(!source.is_handoff_in_progress());
    let context2 = source.start_relocation_handoff("t").unwrap();
    assert_eq!(context, context2);
    target.activate_with_primary_context(context2, 0).unwrap();
    // The new primary holds what the old one did.
    assert_eq!(
        target.applied_cluster_state_version,
        source.applied_cluster_state_version
    );
    assert_eq!(target.checkpoints, source.checkpoints);
    assert_eq!(target.global_checkpoint(), source.global_checkpoint());
    assert_eq!(target.routing, source.routing);
    let (old, new) = (
        source.replication_group().unwrap(),
        target.replication_group().unwrap(),
    );
    assert_eq!(
        (&old.in_sync, &old.tracked, &old.targets),
        (&new.in_sync, &new.tracked, &new.targets)
    );
    source.complete_relocation_handoff();
    assert!(source.is_relocated() && !source.is_primary_mode());
    assert!(!target.is_relocated());
    check(&source);
    assert!(target.is_primary_mode());
    assert_eq!(target.global_checkpoint(), 6);
    check(&target);
    target.update_local_checkpoint("a", 8);
    target.update_local_checkpoint("t", 9);
    assert_eq!(target.global_checkpoint(), 8);
    // A context without this copy is refused.
    let mut other = tracker("z");
    assert!(other.activate_with_primary_context(context, 0).is_err());
}

#[test]
fn a_target_with_a_newer_cluster_state_reapplies_it_after_the_context() {
    let mut source = tracker("p");
    source.update_from_cluster_manager(1, &ids(&["p", "a"]), relocating("p", "t", &[]));
    source.activate_primary_mode(NO_OPS_PERFORMED, 0);
    source.initiate_tracking("t").unwrap();
    source
        .mark_allocation_id_as_in_sync("t", NO_OPS_PERFORMED)
        .unwrap();
    let context = source.start_relocation_handoff("t").unwrap();
    let mut target = tracker("t");
    // The target already saw version 2, which dropped "a".
    target.update_from_cluster_manager(2, &ids(&["p", "t"]), relocating("p", "t", &[]));
    target.activate_with_primary_context(context, 0).unwrap();
    assert!(target.checkpoint_state("a").is_none());
    check(&target);
}

#[test]
fn a_relocating_primary_is_the_primary_and_its_target_a_copy() {
    let mut t = tracker("p");
    let table = ShardRoutingTable {
        copies: vec![
            ShardCopy {
                state: CopyState::Relocating { target: "t".into() },
                ..ShardCopy::started("p", "n1", true)
            },
            ShardCopy::initializing("t", "n2", true),
        ],
        unassigned: 0,
    };
    t.update_from_cluster_manager(1, &ids(&["p"]), table);
    t.activate_primary_mode(3, 0);
    assert_eq!(t.global_checkpoint(), 3);
    assert!(t.checkpoint_state("t").is_some());
    t.set_operation_primary_term(4);
    assert_eq!(t.operation_primary_term(), 4);
    check(&t);
}

#[test]
fn a_copy_not_replicated_by_documents_never_bounds_the_global_checkpoint() {
    let mut source = tracker("p");
    source.update_from_cluster_manager(1, &ids(&["p"]), relocating("p", "t", &[]));
    source.activate_primary_mode(NO_OPS_PERFORMED, 0);
    source.update_local_checkpoint("p", 6);
    let mut context = source.start_relocation_handoff("t").unwrap();
    context
        .checkpoints
        .insert("t".into(), CheckpointState::new(true, true));
    let segments = CheckpointState {
        replicated: false,
        ..CheckpointState::new(true, true)
    };
    context.checkpoints.insert("x".into(), segments);
    context.checkpoints.insert(
        "y".into(),
        CheckpointState {
            in_sync: false,
            ..segments
        },
    );
    let mut t = tracker("t");
    t.activate_with_primary_context(context, 0).unwrap();
    t.update_local_checkpoint("t", 8);
    assert_eq!(t.global_checkpoint(), 6);
    t.update_local_checkpoint("p", 9);
    assert_eq!(
        t.global_checkpoint(),
        8,
        "x never reported, and does not count"
    );
    assert!(!t.in_sync_global_checkpoints().contains_key("x"));
    assert_eq!(
        t.mark_allocation_id_as_in_sync("y", 0).unwrap(),
        InSync::Done
    );
    check(&t);
}
