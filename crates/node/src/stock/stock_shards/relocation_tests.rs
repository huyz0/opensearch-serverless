//! A Java primary relocating onto this member: the target recovers as a
//! replica does, takes the primary context its source hands off, and is
//! opened leading the group the context names.

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::{ShardRouting, state};
use oss_stock_wire::recovery::StartRecoveryRequest;
use oss_stock_wire::recovery::handoff::{
    CheckpointState, HandoffPrimaryContextRequest, PrimaryContext,
};
use oss_testkit::TempDir;
use oss_transport::stream::TaskId;

use super::super::data_plane::{Assigned, Engine, INDEX, Prepared, routing, test_state};
use super::super::shard_actions::Copy;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_doc::mapping::Mapping;
use oss_stock_wire::recovery::actions::HANDOFF_PRIMARY_CONTEXT;
use oss_transport::client::CallError;

use super::recovery_support::{
    LOCAL, Primary, call, encode, member, member_gated, settle, shard, uuid,
};
use super::shards::lock;
use crate::writer::GrowthGate;
use oss_writer::index::Expect;

/// The primary `p0` on the manager, relocating here as `t0`.
fn source(state: &ClusterState) -> ShardRouting {
    let manager = state.nodes.cluster_manager.clone().unwrap();
    let mut copy = routing(&manager, true, state::RELOCATING, "p0");
    copy.relocating_node_id = Some(LOCAL.to_owned());
    copy.allocation_id.as_mut().unwrap().relocation_id = Some("t0".to_owned());
    copy.expected_shard_size = Some(0);
    copy
}

fn relocating() -> ClusterState {
    let mut state = test_state(1, LOCAL, &[]);
    let copy = source(&state);
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    table.shards = vec![copy];
    index.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

fn target() -> Assigned {
    Assigned {
        shard: shard(),
        copy: Copy {
            allocation_id: "t0".into(),
            primary: true,
            primary_term: 1,
        },
        initializing: true,
        relocation_target: true,
        recovery: "peer recovery",
        closed: false,
    }
}

/// The handoff `p0` sends: both copies in sync at its checkpoints.
fn handoff(start: &StartRecoveryRequest, local: i64, global: i64) -> Vec<u8> {
    handoff_for(start, "t0", local, global)
}

/// The handoff `p0` sends to `target`.
fn handoff_for(start: &StartRecoveryRequest, target: &str, local: i64, global: i64) -> Vec<u8> {
    let at = CheckpointState {
        local_checkpoint: local,
        global_checkpoint: global,
        in_sync: true,
        tracked: true,
        replicated: true,
    };
    let request = HandoffPrimaryContextRequest {
        parent: TaskId::EMPTY,
        recovery_id: start.recovery_id,
        shard: shard(),
        context: PrimaryContext {
            cluster_state_version: 1,
            checkpoints: vec![("p0".to_owned(), at), (target.to_owned(), at)],
            routing: vec![source(&relocating())],
        },
    };
    encode(|o| {
        request.write(o, |copies, o| {
            o.string(INDEX)?;
            o.string(&uuid())?;
            o.vint(0)?;
            o.count(copies.len())?;
            for copy in copies {
                copy.write(o)
                    .map_err(|e| oss_stock_wire::Error::unsupported("a copy", e.to_string()))?;
            }
            Ok(())
        })
    })
}

// AC-1, AC-2
#[test]
fn a_relocating_primary_hands_its_context_to_the_target_here() {
    let root = TempDir::new("stock-relocation-target");
    let primary = Primary::new(4, false);
    *primary.handoff.lock().unwrap() = Some(handoff);
    let state = relocating();
    let (stock, _, _) = member(&root, &primary, state.clone());
    let copy = target();
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    let starts = primary.starts.lock().unwrap().clone();
    assert!(
        starts.iter().all(|(s, _)| s.primary_relocation),
        "{starts:?}"
    );
    stock.open(&state, &copy).unwrap();

    let slot = stock.slot(&copy.shard).unwrap();
    let (own, stats, targets, leases) = lock(&slot)
        .with_primary(|engine, group| {
            (
                group.own().to_owned(),
                engine.seq_no_stats(),
                group.targets().0,
                super::lease_state::set_to_wire(group.leases()),
            )
        })
        .expect("leads its group");
    assert_eq!(own, "t0");
    // The leases its recovery's operations carried: the tracker the
    // context activates is the replica's, as Java's.
    assert_eq!(leases, super::lease_tests::recovery_leases());
    assert_eq!(stats.local_checkpoint, 3);
    let to: Vec<&str> = targets.iter().map(|t| t.allocation_id.as_str()).collect();
    assert_eq!(
        to,
        ["p0"],
        "the old primary is replicated to until it leaves"
    );
}

// AC-3
#[test]
fn a_target_its_source_never_handed_off_to_is_not_opened() {
    let root = TempDir::new("stock-relocation-no-handoff");
    let primary = Primary::new(1, false);
    let state = relocating();
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = target();
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    let refused = stock.open(&state, &copy).unwrap_err();
    assert!(refused.contains("hand off"), "{refused}");
    // A handoff naming no recovery under way takes nothing.
    let start = primary.starts.lock().unwrap()[0].0.clone();
    let stray = StartRecoveryRequest {
        recovery_id: 999,
        ..start
    };
    let body = handoff(&stray, 0, 0);
    let answer = call(&handlers, HANDOFF_PRIMARY_CONTEXT, &body);
    assert!(answer.is_err());
    let slot = stock.slot(&copy.shard).unwrap();
    assert!(lock(&slot).group.is_none());
}

// AC-4
#[test]
fn a_target_handed_its_context_takes_no_replica_phase() {
    let root = TempDir::new("stock-relocation-no-replica");
    let primary = Primary::new(2, false);
    *primary.handoff.lock().unwrap() = Some(handoff);
    let state = relocating();
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = target();
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    let body = super::replica_support::refresh_body(super::replica_support::To {
        allocation_id: "t0",
        primary_term: 1,
        global_checkpoint: 1,
    });
    let refused = call(
        &handlers,
        super::super::shard_actions::broadcast::REFRESH_REPLICA,
        &body,
    )
    .unwrap_err();
    assert!(
        refused
            .root()
            .message
            .as_deref()
            .unwrap_or("")
            .contains("primary takes no replica"),
        "{refused:?}"
    );
}

// AC-7
#[test]
fn a_target_whose_recovery_fails_after_the_handoff_is_failed_not_retried() {
    let root = TempDir::new("stock-relocation-fail-after");
    let primary = Primary::new(2, false);
    *primary.handoff.lock().unwrap() = Some(handoff);
    // A lost connection is otherwise asked again.
    *primary.fail_after.lock().unwrap() = Some(CallError::Unreached);
    let state = relocating();
    let (stock, _, _) = member(&root, &primary, state.clone());
    let copy = target();
    match settle(&stock, &state, &copy) {
        Prepared::Failed(why) => assert!(why.contains("handed off"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(primary.starts.lock().unwrap().len(), 1, "asked once");
}

// AC-8
#[test]
fn a_handoff_sent_again_is_taken_once_and_a_replica_recovery_takes_none() {
    let root = TempDir::new("stock-relocation-handoff-again");
    let primary = Primary::new(2, false);
    *primary.handoff.lock().unwrap() = Some(handoff);
    let state = relocating();
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = target();
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    let start = primary.starts.lock().unwrap()[0].0.clone();
    let again = handoff(&start, 0, 0);
    call(&handlers, HANDOFF_PRIMARY_CONTEXT, &again).expect("taken already");
    stock.open(&state, &copy).unwrap();
    let slot = stock.slot(&copy.shard).unwrap();
    let local = lock(&slot)
        .with_primary(|engine, _| engine.seq_no_stats().local_checkpoint)
        .unwrap();
    assert_eq!(local, 1, "the first context stands");

    // A replica's recovery is handed no primary context.
    let root = TempDir::new("stock-relocation-replica-handoff");
    let primary = Primary::new(2, false);
    let mut state = test_state(1, LOCAL, &[]);
    let manager = state.nodes.cluster_manager.clone().unwrap();
    let replica = routing(LOCAL, false, state::INITIALIZING, "r0");
    let primary_copy = routing(&manager, true, state::STARTED, "p0");
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    table.shards = vec![primary_copy, replica];
    index.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    let (stock, _, handlers) = member(&root, &primary, state.clone());
    let copy = Assigned {
        copy: Copy {
            allocation_id: "r0".into(),
            primary: false,
            primary_term: 1,
        },
        relocation_target: false,
        ..target()
    };
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    // Its recovery is still the one held, under the id the handoff names.
    let start = primary.starts.lock().unwrap()[0].0.clone();
    let body = handoff_for(&start, "r0", 1, 1);
    assert!(call(&handlers, HANDOFF_PRIMARY_CONTEXT, &body).is_err());
    let slot = stock.slot(&copy.shard).unwrap();
    assert!(lock(&slot).group.is_none(), "a replica stays a replica");
}

/// The cluster's mapping as a gate that counts what it is asked.
struct Counts(AtomicUsize);

impl GrowthGate for Counts {
    fn held(&self, _: &str, _: &str, addition: &Mapping) -> Option<Arc<Mapping>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(Arc::new(addition.clone()))
    }
}

// AC-9
#[test]
fn a_relocated_primary_holds_new_fields_at_the_cluster_mapping() {
    let root = TempDir::new("stock-relocation-gate");
    let primary = Primary::new(2, false);
    *primary.handoff.lock().unwrap() = Some(handoff);
    let state = relocating();
    let gate = Arc::new(Counts(AtomicUsize::new(0)));
    let (stock, _, _) = member_gated(&root, &primary, state.clone(), gate.clone());
    let copy = target();
    assert!(matches!(settle(&stock, &state, &copy), Prepared::Ready));
    stock.open(&state, &copy).unwrap();
    let slot = stock.slot(&copy.shard).unwrap();
    lock(&slot)
        .with_primary(|engine, _| {
            engine.index("new", br#"{"fresh":1}"#, None, false, &Expect::default())
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        gate.0.load(Ordering::SeqCst),
        1,
        "the new field waited on the gate"
    );
}

/// A handoff whose context tracks the target behind where it is.
fn handoff_behind(start: &StartRecoveryRequest, local: i64, global: i64) -> Vec<u8> {
    handoff(start, local.saturating_sub(1), global)
}

// AC-3
#[test]
fn a_context_that_does_not_fit_the_target_is_refused() {
    let root = TempDir::new("stock-relocation-behind");
    let primary = Primary::new(2, false);
    *primary.handoff.lock().unwrap() = Some(handoff_behind);
    let state = relocating();
    let (stock, _, _) = member(&root, &primary, state.clone());
    match settle(&stock, &state, &target()) {
        Prepared::Failed(why) => assert!(why.contains("local checkpoint"), "{why}"),
        other => panic!("{other:?}"),
    }
}
