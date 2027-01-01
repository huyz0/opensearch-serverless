use std::sync::Arc;

use oss_stock_cluster_state::customs::common::Index;
use oss_stock_cluster_state::customs::graveyard::Graveyard;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::SplitShardsMetadata;
use oss_stock_cluster_state::{ClusterState, SettingValue, Settings};
use oss_stock_leader::{AdminOp, AdminTimeouts, LeaderEffect, TaskFailure};
use oss_stock_metadata::Kind;

use crate::leader_routing::{routed, taken};
use crate::leader_sim::{L, Setup, accepted, leader, peer, settle, vote};

const UUID: &str = "i-uuid";

fn index_metadata(name: &str, uuid: &str) -> IndexMetadata {
    let mut settings = Settings::default();
    settings
        .0
        .insert("index.uuid".into(), SettingValue::String(uuid.into()));
    IndexMetadata {
        name: name.into(),
        version: 1,
        mapping_version: 1,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 1,
        state: 0,
        settings,
        mappings: Default::default(),
        aliases: Default::default(),
        custom_data: Default::default(),
        in_sync_allocation_ids: Default::default(),
        rollover_infos: Default::default(),
        system: false,
        context: None,
        ingestion_paused: None,
        split_shards: SplitShardsMetadata::default(),
        primary_terms: Default::default(),
    }
}

fn indexed(s: &mut ClusterState) {
    for (name, uuid) in [("i", UUID), ("j", "j-uuid")] {
        s.metadata
            .indices
            .insert(name.into(), Arc::new(index_metadata(name, uuid)));
    }
}

fn index(name: &str, uuid: &str) -> Index {
    Index {
        name: name.into(),
        uuid: uuid.into(),
    }
}

/// A leader over indices `i` and `j`, with Java data nodes `d0` and `d1`.
fn leader_with(limit: usize, fail: &'static [&'static str]) -> (L, crate::leader_routing::Calls) {
    routed(
        Setup {
            nodes: vec![peer("d0", false), peer("d1", false)],
            edit: indexed,
            limit,
            ..Setup::default()
        },
        fail,
    )
}

fn timeouts(ack_ms: u64) -> AdminTimeouts {
    AdminTimeouts {
        queue_ms: Some(30_000),
        ack_ms,
    }
}

/// The metadata task answers among `effects`, by call.
fn answered(effects: &[LeaderEffect<u32>]) -> Vec<(u32, Result<bool, TaskFailure>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::AdminAnswer { call, result } => Some((*call, result.clone())),
            _ => None,
        })
        .collect()
}

fn applied_state(effects: &[LeaderEffect<u32>]) -> Arc<ClusterState> {
    effects
        .iter()
        .find_map(|e| match e {
            LeaderEffect::Apply { state, .. } => Some(Arc::clone(state)),
            _ => None,
        })
        .expect("a state applied")
}

#[test]
fn a_delete_publishes_rerouted_then_answers_once_every_node_applied() {
    let (mut l, calls) = leader_with(16, &[]);
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 1_234),
        timeouts(30_000),
        5,
    );
    let seen = settle(&mut l, 5, &[]);
    assert_eq!(answered(&seen), [(1, Ok(true))]);
    let state = applied_state(&seen);
    assert!(state.metadata.indices.get("i").is_none());
    assert!(state.metadata.indices.get("j").is_some());
    let graveyard = state
        .metadata
        .customs
        .get("index-graveyard")
        .and_then(|c| c.as_any().downcast_ref::<Graveyard>())
        .expect("a graveyard");
    assert_eq!(graveyard.tombstones.len(), 1);
    assert_eq!(graveyard.tombstones[0].delete_date_millis, 1_234);
    assert_eq!(state.minimum_cluster_manager_nodes, 9, "rerouted");
    assert_eq!(
        taken(&calls),
        ["reroute deleted indices [[[i/i-uuid]]] at 5"]
    );
    assert!(l.is_idle());
}

#[test]
fn a_refused_delete_fails_with_java_s_exception_and_publishes_nothing() {
    let (mut l, calls) = leader_with(16, &[]);
    l.admin(
        1,
        AdminOp::delete(vec![index("gone", "u")], 0),
        timeouts(30_000),
        0,
    );
    let seen = settle(&mut l, 0, &[]);
    let answers = answered(&seen);
    let [(1, Err(TaskFailure::Metadata(failure)))] = answers.as_slice() else {
        panic!("{seen:?}");
    };
    assert_eq!(failure.kind, Kind::IndexNotFound);
    assert_eq!(failure.message, "no such index [gone]");
    assert!(
        !seen
            .iter()
            .any(|e| matches!(e, LeaderEffect::Publish { .. }))
    );
    assert!(taken(&calls).is_empty());
}

#[test]
fn a_failed_reroute_fails_the_delete() {
    let (mut l, _) = leader_with(16, &["reroute"]);
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(30_000),
        0,
    );
    let seen = settle(&mut l, 0, &[]);
    assert!(matches!(
        answered(&seen).as_slice(),
        [(1, Err(TaskFailure::Exception { .. }))]
    ));
}

#[test]
fn each_delete_is_its_own_batch() {
    let (mut l, _) = leader_with(16, &[]);
    // Both queue while nothing publishes yet; each publishes alone.
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(30_000),
        0,
    );
    l.admin(
        2,
        AdminOp::delete(vec![index("j", "j-uuid")], 0),
        timeouts(30_000),
        0,
    );
    let pending = l.pending_tasks(0);
    assert!(
        pending
            .iter()
            .any(|t| t.source == "delete-index [[j/j-uuid]]" && !t.executing)
    );
    let seen = settle(&mut l, 0, &[]);
    let publications = seen
        .iter()
        .filter(|e| matches!(e, LeaderEffect::Apply { .. }))
        .count();
    assert_eq!(publications, 2);
    assert_eq!(answered(&seen), [(1, Ok(true)), (2, Ok(true))]);
}

#[test]
fn a_full_queue_throttles_and_stepping_down_fails_what_is_queued() {
    // A published task's wait counts against the bound until answered.
    let (mut l, _) = leader_with(2, &[]);
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(30_000),
        0,
    );
    // The first publishes, unanswered; the second fills the queue.
    l.admin(
        2,
        AdminOp::delete(vec![index("j", "j-uuid")], 0),
        timeouts(30_000),
        0,
    );
    l.admin(
        3,
        AdminOp::delete(vec![index("j", "j-uuid")], 0),
        timeouts(30_000),
        0,
    );
    let seen = settle(&mut l, 0, &["d0", "d1"]);
    assert!(matches!(
        answered(&seen).as_slice(),
        [(3, Err(TaskFailure::Throttled(_)))]
    ));
    // Stepping down, the committed task's wait answers false and the
    // queued one fails.
    l.step_down("test");
    let answers = answered(&settle(&mut l, 0, &[]));
    assert!(
        matches!(
            answers.as_slice(),
            [(1, Ok(false)), (2, Err(TaskFailure::NotClusterManager))]
        ),
        "{answers:?}"
    );
    l.admin(
        4,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(30_000),
        0,
    );
    assert_eq!(
        answered(&settle(&mut l, 0, &[])),
        [(4, Err(TaskFailure::NotClusterManager))]
    );
}

#[test]
fn stepping_down_answers_a_task_waiting_on_acks_false() {
    let (mut l, _) = leader_with(16, &[]);
    let _ = owed_by_d0(&mut l, 60_000);
    l.step_down("test");
    assert_eq!(answered(&settle(&mut l, 30_000, &[])), [(1, Ok(false))]);
}

/// Publishes a delete of `i`, `d1` accepting and `d0` silent, then
/// finishes the round at its publish time-out: the state applied, `d0`'s
/// ack owed. Returns the state's version.
fn owed_by_d0(l: &mut L, ack_ms: u64) -> i64 {
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(ack_ms),
        0,
    );
    let seen = settle(l, 0, &["d0"]);
    assert!(answered(&seen).is_empty());
    let version = seen
        .iter()
        .find_map(|e| match e {
            LeaderEffect::Publish { version, .. } => Some(*version),
            _ => None,
        })
        .expect("published");
    l.wake(30_000);
    let seen = settle(l, 30_000, &["d0"]);
    assert!(seen.iter().any(|e| matches!(e, LeaderEffect::Apply { .. })));
    assert!(answered(&seen).is_empty(), "d0 owes its ack");
    version
}

#[test]
fn an_ack_owed_past_the_time_out_answers_false() {
    let (mut l, _) = leader_with(16, &[]);
    let _ = owed_by_d0(&mut l, 40_000);
    assert_eq!(l.next_wake_ms(), Some(40_000));
    l.wake(39_999);
    assert!(answered(&settle(&mut l, 39_999, &["d0"])).is_empty());
    l.wake(40_000);
    assert_eq!(answered(&settle(&mut l, 40_000, &["d0"])), [(1, Ok(false))]);
}

/// Polls every effect as [`settle`] does, except that `d0`'s commit
/// is held back: its call is returned instead.
fn settle_holding_d0_commit(l: &mut L, now: u64) -> (Vec<LeaderEffect<u32>>, Option<i64>) {
    let mut held = None;
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let term = l.coordination().current_term();
                l.publish_response(to, *version, accepted(term, *version, Some(vote(to))), now);
            }
            LeaderEffect::Commit { to, version, .. } if to.id == "d0" => held = Some(*version),
            LeaderEffect::Commit { to, version, .. } => {
                l.commit_response(to, *version, Ok(()), now);
            }
            LeaderEffect::Apply { version, .. } => l.applied(*version, now),
            _ => {}
        }
        seen.push(effect);
    }
    (seen, held)
}

#[test]
fn an_ack_owed_to_a_dropped_round_is_answered_false_at_its_deadline() {
    let (mut l, _) = leader_with(16, &[]);
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(60_000),
        0,
    );
    let (seen, held) = settle_holding_d0_commit(&mut l, 0);
    assert!(answered(&seen).is_empty());
    let version = held.expect("d0 was sent the commit");
    // The round ends at its publish time-out, d0's answer still owed.
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    assert!(seen.iter().any(|e| matches!(e, LeaderEffect::Apply { .. })));
    assert!(answered(&seen).is_empty(), "d0 owes its ack");
    // A later publication replaces the round d0 has not answered.
    l.admin(
        2,
        AdminOp::delete(vec![index("j", "j-uuid")], 0),
        timeouts(60_000),
        30_000,
    );
    let seen = settle(&mut l, 30_000, &[]);
    assert_eq!(answered(&seen), [(2, Ok(true))]);
    // The round is gone: its late commit answer no longer counts.
    l.commit_response(&peer("d0", false), version, Ok(()), 31_000);
    assert!(answered(&settle(&mut l, 31_000, &[])).is_empty());
    l.wake(60_000);
    assert_eq!(answered(&settle(&mut l, 60_000, &[])), [(1, Ok(false))]);
}

#[test]
fn a_queued_task_timing_out_leaves_the_one_publishing_waiting_on_its_acks() {
    let (mut l, _) = leader_with(16, &[]);
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(60_000),
        0,
    );
    let (seen, held) = settle_holding_d0_commit(&mut l, 0);
    assert!(answered(&seen).is_empty() && held.is_some());
    let queued = AdminTimeouts {
        queue_ms: Some(10),
        ack_ms: 60_000,
    };
    l.admin(2, AdminOp::delete(vec![index("j", "j-uuid")], 0), queued, 0);
    l.wake(10);
    assert!(matches!(
        answered(&settle(&mut l, 10, &[])).as_slice(),
        [(2, Err(TaskFailure::TimedOut { .. }))]
    ));
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    assert!(seen.iter().any(|e| matches!(e, LeaderEffect::Apply { .. })));
    assert!(answered(&seen).is_empty(), "d0 still owes its ack");
    assert_eq!(l.next_wake_ms(), Some(60_000));
}

#[test]
fn a_state_not_applied_answers_false_and_one_not_committed_fails() {
    let (mut l, _) = leader_with(16, &[]);
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(60_000),
        0,
    );
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let term = l.coordination().current_term();
                l.publish_response(to, *version, accepted(term, *version, Some(vote(to))), 0);
            }
            LeaderEffect::Commit { to, version, .. } => l.commit_response(to, *version, Ok(()), 0),
            LeaderEffect::Apply { version, .. } => l.apply_failed(*version, "boom", 0),
            _ => {}
        }
        seen.push(effect);
    }
    // Committed, the acks decide: this node's failed apply answers false.
    assert_eq!(answered(&seen), [(1, Ok(false))]);
    assert_eq!(l.next_wake_ms(), None);

    // A voter that never accepts: the publication cannot commit.
    let j1 = peer("j1", true);
    let mut l = leader(Setup {
        nodes: vec![j1.clone()],
        config: vec!["rust", "j1"],
        voters: vec![j1],
        edit: indexed,
        ..Setup::default()
    });
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(60_000),
        0,
    );
    assert!(answered(&settle(&mut l, 0, &["j1"])).is_empty());
    l.wake(30_000);
    assert!(matches!(
        answered(&settle(&mut l, 30_000, &[])).as_slice(),
        [(1, Err(TaskFailure::FailedToCommit(_)))]
    ));
}

#[test]
fn handing_the_role_on_keeps_an_answer_every_node_gave() {
    let mut l = leader(Setup {
        nodes: vec![peer("j1", true), peer("d0", false)],
        edit: indexed,
        ..Setup::default()
    });
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(60_000),
        0,
    );
    let seen = settle(&mut l, 0, &[]);
    assert!(
        seen.iter()
            .any(|e| matches!(e, LeaderEffect::Abdicated { .. })),
        "{seen:?}"
    );
    assert_eq!(answered(&seen), [(1, Ok(true))]);
}

#[test]
fn a_node_failing_the_commit_or_no_budget_answers_false() {
    let (mut l, _) = leader_with(16, &[]);
    l.admin(
        1,
        AdminOp::delete(vec![index("i", UUID)], 0),
        timeouts(30_000),
        0,
    );
    let mut seen = Vec::new();
    while let Some(effect) = l.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } => {
                let term = l.coordination().current_term();
                l.publish_response(to, *version, accepted(term, *version, Some(vote(to))), 0);
            }
            LeaderEffect::Commit { to, version, .. } => {
                let result = if to.id == "d1" {
                    Err("boom".to_owned())
                } else {
                    Ok(())
                };
                l.commit_response(to, *version, result, 0);
            }
            LeaderEffect::Apply { version, .. } => l.applied(*version, 0),
            _ => {}
        }
        seen.push(effect);
    }
    assert_eq!(answered(&seen), [(1, Ok(false))]);

    l.admin(
        2,
        AdminOp::delete(vec![index("j", "j-uuid")], 0),
        timeouts(0),
        0,
    );
    assert_eq!(answered(&settle(&mut l, 0, &[])), [(2, Ok(false))]);
}
