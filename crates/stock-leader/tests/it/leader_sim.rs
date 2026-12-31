//! A leader over a persisted state that can be made to fail, and a loop
//! that answers its publications as Java nodes would.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use oss_stock_cluster_state::{ClusterState, Set};
use oss_stock_coordination::wire::{Join, JoinRequest, PublishResponse, PublishWithJoinResponse};
use oss_stock_leader::{
    Allocator, FailedCopy, Leader, LeaderEffect, LeaderSettings, Limits, ShardCopy, StateBudget,
    TaskFailure, Unbounded,
};
use oss_stock_manager::caretaker::Handover;
use oss_stock_manager::{
    CoordinationState, DefaultElectionStrategy, InMemoryPersistedState, PersistError,
    PersistedState,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::rounds::node;
use crate::support::state;

/// The term the leader was elected in.
pub(crate) const TERM: i64 = 2;

/// A persisted state whose writes fail once `fail` is set.
pub(crate) struct Store {
    inner: InMemoryPersistedState,
    fail: Arc<AtomicBool>,
}

impl PersistedState for Store {
    fn current_term(&self) -> i64 {
        self.inner.current_term()
    }

    fn last_accepted(&self) -> &ClusterState {
        self.inner.last_accepted()
    }

    fn set_current_term(&mut self, term: i64) -> Result<(), PersistError> {
        self.check()?;
        self.inner.set_current_term(term)
    }

    fn set_last_accepted(&mut self, state: ClusterState) -> Result<(), PersistError> {
        self.check()?;
        self.inner.set_last_accepted(state)
    }
}

impl Store {
    fn check(&self) -> Result<(), PersistError> {
        if self.fail.load(Ordering::Relaxed) {
            return Err(PersistError {
                message: "disk full".to_owned(),
            });
        }
        Ok(())
    }
}

pub(crate) type L = Leader<Store, DefaultElectionStrategy, u32>;

/// A node with an address of its own.
pub(crate) fn peer(id: &str, manager: bool) -> DiscoveryNode {
    let mut n = node(id, &format!("{id}-eph"), manager);
    n.address.port = 9300 + id.bytes().map(i32::from).sum::<i32>();
    n
}

/// A node announcing itself a Rust manager.
pub(crate) fn rust_peer(id: &str) -> DiscoveryNode {
    let mut n = peer(id, true);
    n.attributes
        .push(("oss_cluster_manager".to_owned(), "leader".to_owned()));
    n
}

pub(crate) fn rust() -> DiscoveryNode {
    rust_peer("rust")
}

pub(crate) fn config(ids: &[&str]) -> Set<String> {
    Set::from_vec(ids.iter().map(|id| (*id).to_owned()).collect())
}

/// A vote of `source` for the leader in its term.
pub(crate) fn vote(source: &DiscoveryNode) -> Join {
    Join {
        source: source.clone(),
        target: rust(),
        term: TERM,
        last_accepted_term: 1,
        last_accepted_version: 5,
    }
}

/// A vote of `source` for the leader in `term`.
pub(crate) fn vote_in(source: &DiscoveryNode, term: i64) -> Join {
    Join {
        term,
        ..vote(source)
    }
}

pub(crate) fn join_request(source: &DiscoveryNode) -> JoinRequest {
    JoinRequest {
        parent: TaskId::EMPTY,
        source: source.clone(),
        minimum_term: TERM,
        join: Some(vote(source)),
    }
}

/// An allocator that changes nothing.
pub(crate) struct NoAllocation;

impl Allocator for NoAllocation {
    fn adapt_auto_expand_replicas(
        &mut self,
        _state: &ClusterState,
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        Ok(None)
    }

    fn disassociate_dead_nodes(
        &mut self,
        _state: &ClusterState,
        _reason: &str,
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        Ok(None)
    }

    fn reroute(
        &mut self,
        _state: &ClusterState,
        _reason: &str,
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        Ok(None)
    }

    fn apply_started_shards(
        &mut self,
        _state: &ClusterState,
        _started: &[ShardCopy],
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        Ok(None)
    }

    fn apply_failed_shards(
        &mut self,
        _state: &ClusterState,
        _failed: &[FailedCopy],
        _stale: &[ShardCopy],
        _now_ms: u64,
    ) -> Result<Option<ClusterState>, TaskFailure> {
        Ok(None)
    }
}

/// How a leader is made.
pub(crate) struct Setup {
    pub(crate) nodes: Vec<DiscoveryNode>,
    pub(crate) config: Vec<&'static str>,
    pub(crate) voters: Vec<DiscoveryNode>,
    pub(crate) limit: usize,
    pub(crate) budget: Box<dyn StateBudget + Send>,
    pub(crate) allocator: Box<dyn Allocator + Send>,
    pub(crate) fail: Arc<AtomicBool>,
    /// A change to the handed-over state, after its nodes are in.
    pub(crate) edit: fn(&mut ClusterState),
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            config: vec!["rust"],
            voters: Vec::new(),
            limit: 16,
            budget: Box::new(Unbounded),
            allocator: Box::new(NoAllocation),
            fail: Arc::new(AtomicBool::new(false)),
            edit: |_| {},
        }
    }
}

/// The hand-over of a node elected in [`TERM`] by its own vote and the
/// voters', over a state of term 1 version 5 that names it the manager,
/// with its elected state, version 6, committed.
pub(crate) fn handover(setup: &Setup) -> Handover<Store, DefaultElectionStrategy> {
    let local = rust();
    let mut s = state(5);
    s.metadata.coordination.term = 1;
    let voters = config(&setup.config);
    s.metadata.coordination.last_committed = voters.clone();
    s.metadata.coordination.last_accepted = voters;
    s.nodes.nodes.insert(local.id.clone(), local.clone());
    for n in &setup.nodes {
        s.nodes.nodes.insert(n.id.clone(), n.clone());
    }
    s.nodes.cluster_manager = Some(local.id.clone());
    (setup.edit)(&mut s);
    let store = Store {
        inner: InMemoryPersistedState::new(1, s),
        fail: Arc::clone(&setup.fail),
    };
    let mut coordination = CoordinationState::new(local.clone(), store, DefaultElectionStrategy);
    let own = coordination
        .handle_start_join(&local, TERM)
        .expect("a later term");
    coordination.handle_join(&own).expect("its own vote");
    for voter in &setup.voters {
        coordination.handle_join(&vote(voter)).expect("a vote");
    }
    assert!(coordination.election_won());
    // The caretaker's elected state, committed in its term.
    let mut elected = coordination.last_accepted().clone();
    elected.metadata.coordination.term = TERM;
    elected.version = 6;
    coordination.handle_client_value(&elected).expect("a value");
    let accepted = coordination
        .handle_publish_request(elected)
        .expect("accepted");
    let mut commit = None;
    for voter in std::iter::once(&local).chain(&setup.voters) {
        commit = commit.or(coordination
            .handle_publish_response(voter, accepted)
            .expect("counted"));
    }
    let commit = commit.expect("a publish quorum");
    coordination
        .handle_commit(commit.term, commit.version)
        .expect("committed");
    Handover {
        coordination,
        max_term_seen: TERM,
        last_join: Some(own),
        discovered: Vec::new(),
    }
}

/// A leader whose first follower checks were taken and left unanswered.
pub(crate) fn leader(setup: Setup) -> L {
    let mut l = checked_leader(setup);
    while let Some(effect) = l.poll() {
        assert!(
            matches!(effect, LeaderEffect::FollowerCheck { .. }),
            "{effect:?}"
        );
    }
    l
}

/// A leader as handed over, its first follower checks still to poll.
pub(crate) fn checked_leader(setup: Setup) -> L {
    let handover = handover(&setup);
    let next = AtomicU64::new(1);
    let Ok(leader) = Leader::new(
        handover,
        rust(),
        Limits {
            queued_tasks: setup.limit,
            lag_checks: 4,
        },
        LeaderSettings::default(),
        setup.budget,
        setup.allocator,
        Box::new(move || format!("uuid-{}", next.fetch_add(1, Ordering::Relaxed))),
    ) else {
        panic!("an elected manager leads");
    };
    leader
}

pub(crate) fn accepted(term: i64, version: i64, join: Option<Join>) -> PublishWithJoinResponse {
    PublishWithJoinResponse {
        publish: PublishResponse { term, version },
        join,
    }
}

/// Polls every effect, answering as Java nodes do: each node but those
/// `silent` accepts with its vote and applies the commit, and the
/// leader's own state is applied. Returns every effect seen.
pub(crate) fn settle(leader: &mut L, now: u64, silent: &[&str]) -> Vec<LeaderEffect<u32>> {
    settle_with(leader, now, silent, |to, term| {
        let mut join = vote(to);
        join.term = term;
        Some(join)
    })
}

/// As [`settle`], each acceptance carrying `vote_of(node, term)`.
pub(crate) fn settle_with(
    leader: &mut L,
    now: u64,
    silent: &[&str],
    vote_of: impl Fn(&DiscoveryNode, i64) -> Option<Join>,
) -> Vec<LeaderEffect<u32>> {
    let mut seen = Vec::new();
    while let Some(effect) = leader.poll() {
        match &effect {
            LeaderEffect::Publish { to, version, .. } if !silent.contains(&to.id.as_str()) => {
                let term = leader.coordination().current_term();
                let join = vote_of(to, term);
                leader.publish_response(to, *version, accepted(term, *version, join), now);
            }
            LeaderEffect::Commit { to, version, .. } if !silent.contains(&to.id.as_str()) => {
                leader.commit_response(to, *version, Ok(()), now);
            }
            LeaderEffect::Apply { version, .. } => leader.applied(*version, now),
            _ => {}
        }
        seen.push(effect);
    }
    seen
}

/// A join taken in: requested, validated by the joiner, then settled.
pub(crate) fn join(
    leader: &mut L,
    node: &DiscoveryNode,
    call: u32,
    now: u64,
) -> Vec<LeaderEffect<u32>> {
    assert!(leader.join_request(join_request(node), call, now).is_ok());
    let Some(LeaderEffect::Validate { call, request }) = leader.poll() else {
        panic!("the joiner validates first");
    };
    assert!(leader.join_validated(request, call, Ok(()), now).is_ok());
    settle(leader, now, &[])
}

/// The join answers among `effects`, by call.
pub(crate) fn answers(effects: &[LeaderEffect<u32>]) -> Vec<(u32, Result<(), String>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            LeaderEffect::JoinAnswer { call, result } => {
                Some((*call, result.clone().map_err(|f| format!("{f:?}"))))
            }
            _ => None,
        })
        .collect()
}
