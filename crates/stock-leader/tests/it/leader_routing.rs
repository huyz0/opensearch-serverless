use std::sync::{Arc, Mutex};

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::node_text;
use oss_stock_leader::{Allocator, FailedCopy, LeaderEffect, Priority, ShardCopy, TaskFailure};

use crate::leader_sim::{L, Setup, join, join_request, leader, peer, settle};

/// What the allocator was asked, in order.
pub(crate) type Calls = Arc<Mutex<Vec<String>>>;

/// An allocator that marks each state it makes in
/// `minimum_cluster_manager_nodes` (adapt 7, disassociate 8, reroute 9,
/// started 10, failed 11)
/// and fails the calls named in `fail`. Adapting also sets the routing
/// and metadata versions to 999, which publishing patches when it sees
/// them changed.
pub(crate) struct Marking {
    calls: Calls,
    fail: &'static [&'static str],
}

impl Marking {
    /// A marking allocator that fails nothing, recording into `calls`.
    pub(crate) fn new(calls: &Calls) -> Self {
        Self {
            calls: std::sync::Arc::clone(calls),
            fail: &[],
        }
    }

    fn round(
        &self,
        call: &str,
        detail: String,
        state: &ClusterState,
        mark: i32,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        self.calls
            .lock()
            .expect("not poisoned")
            .push(format!("{call} {detail}"));
        if self.fail.contains(&call) {
            return Err(TaskFailure::Exception {
                exception: "IllegalArgumentException",
                message: format!("{call} failed"),
            });
        }
        let mut next = state.clone();
        next.minimum_cluster_manager_nodes = mark;
        Ok(Some(next))
    }
}

impl Allocator for Marking {
    fn adapt_auto_expand_replicas(
        &mut self,
        state: &ClusterState,
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let mut ids: Vec<&str> = state.nodes.nodes.keys().map(String::as_str).collect();
        ids.sort_unstable();
        let adapted = self.round("adapt", ids.join(","), state, 7)?;
        Ok(adapted.map(|mut next| {
            next.routing_table.version = 999;
            next.metadata.version = 999;
            next
        }))
    }

    fn disassociate_dead_nodes(
        &mut self,
        state: &ClusterState,
        reason: &str,
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let mut ids: Vec<&str> = state.nodes.nodes.keys().map(String::as_str).collect();
        ids.sort_unstable();
        self.round(
            "disassociate",
            format!("{} [{reason}]", ids.join(",")),
            state,
            8,
        )
    }

    fn reroute(
        &mut self,
        state: &ClusterState,
        reason: &str,
        now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        self.round("reroute", format!("{reason} at {now_ms}"), state, 9)
    }

    fn apply_started_shards(
        &mut self,
        state: &ClusterState,
        started: &[ShardCopy],
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let copies: Vec<String> = started.iter().map(copy_text).collect();
        self.round("started", copies.join(","), state, 10)
    }

    fn apply_failed_shards(
        &mut self,
        state: &ClusterState,
        failed: &[FailedCopy],
        stale: &[ShardCopy],
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        let mut copies: Vec<String> = failed
            .iter()
            .map(|f| {
                let stale = if f.mark_as_stale { "!" } else { "" };
                format!("{}@{}{stale} {}", copy_text(&f.copy), f.node, f.message)
            })
            .collect();
        copies.extend(stale.iter().map(|c| format!("stale {}", copy_text(c))));
        self.round("failed", copies.join(","), state, 11)
    }
}

/// `index/uuid/shard/allocation id`.
fn copy_text(copy: &ShardCopy) -> String {
    format!(
        "{}/{}/{}/{}",
        copy.index.name, copy.index.uuid, copy.shard, copy.allocation_id
    )
}

pub(crate) fn routed(setup: Setup, fail: &'static [&'static str]) -> (L, Calls) {
    let calls = Calls::default();
    let l = leader(Setup {
        allocator: Box::new(Marking {
            calls: Arc::clone(&calls),
            fail,
        }),
        ..setup
    });
    (l, calls)
}

pub(crate) fn taken(calls: &Calls) -> Vec<String> {
    std::mem::take(&mut *calls.lock().expect("not poisoned"))
}

/// The states applied among `effects`: version and mark.
pub(crate) fn applied(effects: &[LeaderEffect<u32>]) -> Vec<(i64, i32)> {
    effects
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::Apply { version, state } => {
                Some((*version, state.minimum_cluster_manager_nodes))
            }
            _ => None,
        })
        .collect()
}

/// Leaves a publication of `d1`'s join in flight: `d0` does not answer.
pub(crate) fn in_flight(l: &mut L) {
    assert!(
        l.join_request(join_request(&peer("d1", false)), 1, 0)
            .is_ok()
    );
    let Some(LeaderEffect::Validate { call, request }) = l.poll() else {
        panic!("the joiner validates first");
    };
    assert!(l.join_validated(request, call, Ok(()), 0).is_ok());
    let _ = settle(l, 0, &["d0"]);
}

/// The failures the host is told to log, by task source.
pub(crate) fn failed_tasks(effects: &[LeaderEffect<u32>]) -> Vec<(String, TaskFailure)> {
    effects
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::TaskFailed { source, failure } => Some((source.clone(), failure.clone())),
            _ => None,
        })
        .collect()
}

pub(crate) fn refused(message: &str) -> TaskFailure {
    TaskFailure::Exception {
        exception: "IllegalArgumentException",
        message: message.to_owned(),
    }
}

#[test]
fn a_join_adding_a_node_adapts_replica_counts_in_its_own_state_then_reroutes() {
    let (mut l, calls) = routed(Setup::default(), &[]);
    let seen = join(&mut l, &peer("d1", false), 1, 0);
    assert_eq!(applied(&seen), [(7, 7), (8, 9)]);
    let adapted = seen.iter().find_map(|e| match e {
        LeaderEffect::Apply { version: 7, state } => Some(state),
        _ => None,
    });
    let versions = adapted.map(|s| (s.routing_table.version, s.metadata.version));
    // Publishing raises each version it sees changed.
    assert_eq!(versions, Some((1000, 1000)), "both changed");
    assert_eq!(
        taken(&calls),
        ["adapt d1,rust", "reroute post-join reroute at 0"]
    );
}

#[test]
fn a_join_of_a_node_already_there_adapts_nothing() {
    let d0 = peer("d0", false);
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![d0.clone()],
            ..Setup::default()
        },
        &[],
    );
    let unmarked = l.state().minimum_cluster_manager_nodes;
    let metadata = l.state().metadata.version;
    let seen = join(&mut l, &d0, 1, 0);
    assert_eq!(
        applied(&seen),
        [(7, unmarked)],
        "published to finish the join"
    );
    assert_ne!(unmarked, 7);
    assert_eq!(
        l.state().metadata.version,
        metadata,
        "nothing in it changed"
    );
    assert!(taken(&calls).is_empty());
}

#[test]
fn a_node_rejoining_with_new_roles_adapts_and_reroutes() {
    let d0 = peer("d0", false);
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![d0.clone()],
            ..Setup::default()
        },
        &[],
    );
    // A Rust manager now: no abdication target, so the reroute runs.
    let manager = crate::leader_sim::rust_peer("d0");
    assert_eq!(manager.ephemeral_id, d0.ephemeral_id, "the same process");
    let seen = join(&mut l, &manager, 1, 0);
    assert_eq!(applied(&seen).first(), Some(&(7, 7)));
    assert_eq!(applied(&seen).last().map(|a| a.1), Some(9));
    assert_eq!(
        taken(&calls),
        ["adapt d0,rust", "reroute post-join reroute at 0"]
    );
}

#[test]
fn a_failed_adapt_fails_the_join_batch_after_asking_for_the_reroute() {
    let (mut l, calls) = routed(Setup::default(), &["adapt"]);
    let seen = join(&mut l, &peer("d1", false), 1, 0);
    let answered: Vec<_> = seen
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::JoinAnswer { result, .. } => Some(result.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(answered, [Err(refused("adapt failed"))]);
    // The Java asks for the reroute before adapting.
    assert_eq!(applied(&seen), [(7, 9)]);
    assert!(l.is_leading());
    assert!(!l.state().nodes.nodes.contains_key("d1"));
    assert_eq!(
        taken(&calls),
        ["adapt d1,rust", "reroute post-join reroute at 0"]
    );
}

#[test]
fn a_removed_node_leaves_and_its_copies_are_disassociated() {
    let d0 = peer("d0", false);
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![d0.clone()],
            ..Setup::default()
        },
        &[],
    );
    l.remove_node(d0.clone(), "lagging", 0);
    let seen = settle(&mut l, 0, &[]);
    assert_eq!(applied(&seen), [(7, 8)]);
    assert!(!l.state().nodes.nodes.contains_key("d0"));
    assert_eq!(
        taken(&calls),
        [format!(
            "disassociate rust [{} reason: lagging]",
            node_text(&d0)
        )]
    );
}

#[test]
fn a_removal_that_moves_no_copy_changes_only_the_nodes() {
    let d0 = peer("d0", false);
    let l = leader(Setup {
        nodes: vec![d0.clone()],
        ..Setup::default()
    });
    let mut l = l;
    let before = (l.state().metadata.version, l.state().routing_table.version);
    l.remove_node(d0, "lagging", 0);
    let _ = settle(&mut l, 0, &[]);
    assert_eq!(l.state().version, 7);
    assert_eq!(
        (l.state().metadata.version, l.state().routing_table.version),
        before
    );
}

#[test]
fn removals_batched_describe_every_task_and_skip_nodes_gone() {
    let d0 = peer("d0", false);
    let d2 = peer("d2", false);
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![d0.clone(), d2.clone()],
            ..Setup::default()
        },
        &[],
    );
    in_flight(&mut l);
    // Queued while in flight: the removal of a node gone is not held.
    let mut old = d2.clone();
    old.ephemeral_id = "d2-eph-old".to_owned();
    l.remove_node(d2.clone(), "lagging", 0);
    l.remove_node(old, "disconnected", 0);
    let _ = taken(&calls);
    l.wake(30_000);
    let seen = settle(&mut l, 30_000, &[]);
    assert_eq!(applied(&seen), [(7, 7), (8, 8), (9, 9)]);
    assert_eq!(
        taken(&calls),
        [
            format!(
                "disassociate d0,d1,rust [{} reason: lagging]",
                node_text(&d2)
            ),
            "reroute post-join reroute at 30000".to_owned(),
        ]
    );
}

#[test]
fn a_late_removal_of_an_earlier_process_keeps_the_node_that_rejoined() {
    let mut restarted = peer("d0", false);
    restarted.ephemeral_id = "d0-eph-2".to_owned();
    let (mut l, calls) = routed(
        Setup {
            nodes: vec![restarted],
            ..Setup::default()
        },
        &[],
    );
    l.remove_node(peer("d0", false), "lagging", 0);
    let seen = settle(&mut l, 0, &[]);
    assert!(applied(&seen).is_empty());
    assert!(l.pending_tasks(0).is_empty());
    assert!(taken(&calls).is_empty());
    assert!(l.state().nodes.nodes.contains_key("d0"));
}

#[test]
fn removing_a_node_not_in_the_state_changes_nothing() {
    let (mut l, calls) = routed(Setup::default(), &[]);
    l.remove_node(peer("gone", false), "lagging", 0);
    let seen = settle(&mut l, 0, &[]);
    assert!(applied(&seen).is_empty());
    assert!(taken(&calls).is_empty());
}

#[test]
fn a_failed_disassociation_publishes_nothing_and_is_logged() {
    let d0 = peer("d0", false);
    let (mut l, _calls) = routed(
        Setup {
            nodes: vec![d0.clone()],
            ..Setup::default()
        },
        &["disassociate"],
    );
    l.remove_node(d0, "lagging", 0);
    let seen = settle(&mut l, 0, &[]);
    assert!(applied(&seen).is_empty());
    assert_eq!(
        failed_tasks(&seen),
        [("node-left".to_owned(), refused("disassociate failed"))]
    );
    assert!(l.is_leading());
    assert!(l.state().nodes.nodes.contains_key("d0"));
}

#[test]
fn nothing_is_queued_once_stepped_down() {
    let d0 = peer("d0", false);
    let (mut l, _calls) = routed(
        Setup {
            nodes: vec![d0.clone()],
            ..Setup::default()
        },
        &[],
    );
    l.step_down("a later term");
    l.remove_node(d0, "lagging", 0);
    l.reroute("first", Priority::Normal, 0);
    assert!(l.pending_tasks(0).is_empty());
}
