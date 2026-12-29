//! A stock primary held here relocating to another Rust member: the
//! target is recovered, its context handed off once every operation under
//! way has finished, and the source then turns primary work away while it
//! still takes the new primary's replica phases.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::routing::shard::state;
use oss_stock_wire::bulk::actions::{BULK_SHARD, BULK_SHARD_REPLICA};
use oss_stock_wire::cluster_shard::actions::FAILURE;
use oss_stock_wire::recovery::actions::{HANDOFF_PRIMARY_CONTEXT, START_RECOVERY};
use oss_testkit::TempDir;
use oss_transport::exception::ExceptionKind;

use super::super::data_plane::{Assigned, Engine, INDEX, Prepared};
use super::super::shard_actions::Copy;
use super::primary_source_tests::{
    PRIMARY_NODE, Pair, REPLICA_NODE, cluster, pair_over, sample_start, write,
};
use super::recovery_support::{call, encode, settle, shard};
use super::replica_support::{Item, To, bulk_body, shard_bulk_body};
use super::shards::lock;

/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;

/// The primary `a0` on the first member relocating to the second as `t1`.
fn relocating(version: i64) -> ClusterState {
    let mut state = cluster(version, false);
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    let copy = &mut table.shards[0];
    copy.state = state::RELOCATING;
    copy.relocating_node_id = Some(REPLICA_NODE.to_owned());
    copy.allocation_id.as_mut().unwrap().relocation_id = Some("t1".to_owned());
    copy.expected_shard_size = Some(0);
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
            allocation_id: "t1".into(),
            primary: true,
            primary_term: 1,
        },
        initializing: true,
        relocation_target: true,
        recovery: "peer recovery",
        closed: false,
    }
}

fn relocated(pair: &Pair) -> bool {
    let slot = pair.primary.slot(&shard()).unwrap();
    let held = lock(&slot);
    held.group.as_ref().unwrap().is_relocated()
}

/// Moves the primary to the target member as the data plane does there.
fn relocate(pair: &Pair) -> Prepared {
    settle(&pair.replica, &relocating(2), &target())
}

fn refused_kind(pair: &Pair) -> Option<ExceptionKind> {
    let refused = call(
        &pair.primary_handlers,
        BULK_SHARD,
        &shard_bulk_body(&["late"]),
    )
    .unwrap_err();
    refused.root().kind.clone()
}

// AC-1, AC-2, AC-3
#[test]
fn a_rust_primary_hands_off_to_its_relocation_target_and_then_refuses_writes() {
    let root = TempDir::new("stock-relocation-source");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a", "b", "c"]);
    assert!(matches!(relocate(&pair), Prepared::Ready));
    pair.replica.open(&relocating(2), &target()).unwrap();
    assert!(relocated(&pair));

    let slot = pair.replica.slot(&shard()).unwrap();
    let (own, local, targets) = lock(&slot)
        .with_primary(|engine, group| {
            let to: Vec<String> = group
                .targets()
                .0
                .into_iter()
                .map(|t| t.allocation_id)
                .collect();
            (
                group.own().to_owned(),
                engine.seq_no_stats().local_checkpoint,
                to,
            )
        })
        .expect("the target leads");
    assert_eq!((own.as_str(), local), ("t1", 2));
    assert_eq!(targets, ["a0"], "the old primary until the state drops it");

    // The coordinator routes the write again on a later state.
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
    // The new primary's replica phase is still taken.
    let phase = bulk_body(
        To {
            allocation_id: "a0",
            primary_term: 1,
            global_checkpoint: 2,
        },
        oss_stock_wire::bulk::RefreshPolicy::None,
        &[Item::Index("d", 3, 1)],
    );
    call(&pair.primary_handlers, BULK_SHARD_REPLICA, &phase).expect("a replica phase");
}

// AC-4
#[test]
fn a_handoff_waits_for_the_operations_under_way() {
    let root = TempDir::new("stock-relocation-source-drain");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    let permit = pair.primary.primary_permit(&shard()).unwrap().unwrap();
    let released = Arc::new(AtomicBool::new(false));
    let release = Arc::clone(&released);
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        release.store(true, Ordering::SeqCst);
        drop(permit);
    });
    let seen = Arc::clone(&released);
    *pair.to_replica.before.lock().unwrap() = Some((
        HANDOFF_PRIMARY_CONTEXT,
        Box::new(move || assert!(seen.load(Ordering::SeqCst), "handed off under a permit")),
    ));
    assert!(matches!(relocate(&pair), Prepared::Ready));
    releaser.join().unwrap();
    assert!(relocated(&pair));
}

// AC-5
#[test]
fn a_refused_handoff_leaves_the_source_the_primary() {
    let root = TempDir::new("stock-relocation-source-refused");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    *pair.to_replica.fails.lock().unwrap() = Some(HANDOFF_PRIMARY_CONTEXT);
    assert!(matches!(relocate(&pair), Prepared::Failed(_)));
    assert!(!relocated(&pair));
    let slot = pair.primary.slot(&shard()).unwrap();
    assert!(
        !lock(&slot).group.as_ref().unwrap().is_handing_off(),
        "aborted"
    );
    drop(slot);
    assert_eq!(write(&pair, &["b"]).shard_info.successful, 1);
}

// AC-6
#[test]
fn a_relocation_cancelled_after_the_handoff_fails_the_source_once() {
    let root = TempDir::new("stock-relocation-source-cancelled");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    assert!(matches!(relocate(&pair), Prepared::Ready));
    // The manager cancels the relocation: the source is a started primary.
    pair.primary_state
        .applied(Arc::new(super::super::data_plane::test_state(
            3,
            PRIMARY_NODE,
            &[(0, true, state::STARTED, "a0")],
        )));
    let reported = Arc::new(AtomicBool::new(false));
    let report = Arc::clone(&reported);
    *pair.to_replica.before.lock().unwrap() = Some((
        FAILURE,
        Box::new(move || report.store(true, Ordering::SeqCst)),
    ));
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
    assert!(
        reported.load(Ordering::SeqCst),
        "the copy was reported failed"
    );
    // Once: a later write is refused with no report.
    *pair.to_replica.before.lock().unwrap() = Some((FAILURE, Box::new(|| panic!("again"))));
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
}

// AC-7
#[test]
fn a_relocated_source_recovers_no_other_copy() {
    let root = TempDir::new("stock-relocation-source-no-recovery");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    assert!(matches!(relocate(&pair), Prepared::Ready));
    let start = sample_start(&pair);
    let refused = call(
        &pair.primary_handlers,
        START_RECOVERY,
        &encode(|o| start.write(o)),
    )
    .unwrap_err();
    let message = refused.root().message.clone().unwrap_or_default();
    assert!(message.contains("no longer the primary"), "{message}");
}

/// `state` with the primary `a0` relocating to `target` instead.
fn retargeted(version: i64, target: &str) -> ClusterState {
    let mut state = relocating(version);
    let mut index =
        std::sync::Arc::unwrap_or_clone(state.routing_table.indices.get(INDEX).unwrap().clone());
    let mut table = index.shards.get(&0).unwrap().clone();
    table.shards[0]
        .allocation_id
        .as_mut()
        .unwrap()
        .relocation_id = Some(target.to_owned());
    index.shards.insert(0, table);
    state
        .routing_table
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

fn on_report(pair: &Pair) -> Arc<AtomicBool> {
    let reported = Arc::new(AtomicBool::new(false));
    let report = Arc::clone(&reported);
    *pair.to_replica.before.lock().unwrap() = Some((
        FAILURE,
        Box::new(move || report.store(true, Ordering::SeqCst)),
    ));
    reported
}

// AC-6
#[test]
fn a_relocation_moved_to_another_target_fails_the_source_and_one_done_does_not() {
    let root = TempDir::new("stock-relocation-source-retarget");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    assert!(matches!(relocate(&pair), Prepared::Ready));
    // Done: the state no longer routes the source at all.
    pair.primary_state
        .applied(Arc::new(super::super::data_plane::test_state(
            3,
            REPLICA_NODE,
            &[(0, true, state::STARTED, "t1")],
        )));
    let reported = on_report(&pair);
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
    assert!(
        !reported.load(Ordering::SeqCst),
        "no report for a copy relocated as planned"
    );
    // Moved to another target before the target started.
    pair.primary_state.applied(Arc::new(retargeted(4, "t2")));
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
    assert!(
        reported.load(Ordering::SeqCst),
        "the copy was reported failed"
    );
}

// AC-6
#[test]
fn a_failure_report_the_manager_did_not_take_is_sent_again() {
    let root = TempDir::new("stock-relocation-source-report-again");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    assert!(matches!(relocate(&pair), Prepared::Ready));
    let mut leaderless = retargeted(3, "t2");
    leaderless.nodes.cluster_manager = None;
    pair.primary_state.applied(Arc::new(leaderless));
    let reported = on_report(&pair);
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
    assert!(!reported.load(Ordering::SeqCst), "no manager to report to");
    pair.primary_state.applied(Arc::new(retargeted(4, "t2")));
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
    assert!(
        reported.load(Ordering::SeqCst),
        "reported once a manager is elected"
    );
}

// AC-5
#[test]
fn a_relocation_cancelled_while_its_context_is_sent_leaves_the_source_the_primary() {
    let root = TempDir::new("stock-relocation-source-cancel-in-flight");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    let committed = Arc::clone(&pair.primary_state);
    *pair.to_replica.before.lock().unwrap() = Some((
        HANDOFF_PRIMARY_CONTEXT,
        Box::new(move || committed.applied(Arc::new(cluster(3, false)))),
    ));
    assert!(matches!(relocate(&pair), Prepared::Failed(_)));
    assert!(!relocated(&pair));
    assert_eq!(write(&pair, &["b"]).shard_info.successful, 1);
}

// AC-4
#[test]
fn a_write_while_the_permits_are_blocked_is_routed_again() {
    let root = TempDir::new("stock-relocation-source-blocked");
    let pair = pair_over(&root, &relocating(2), &relocating(2));
    write(&pair, &["a"]);
    let permits = Arc::clone(&lock(&pair.primary.slot(&shard()).unwrap()).permits);
    let blocked = permits.block(Duration::ZERO).unwrap();
    assert_eq!(
        refused_kind(&pair),
        Some(ExceptionKind::OpenSearch(NODE_CLOSED))
    );
    drop(blocked);
    assert_eq!(write(&pair, &["b"]).shard_info.successful, 1);
}
