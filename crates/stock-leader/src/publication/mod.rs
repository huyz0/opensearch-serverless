//! One publication round of the elected manager: send the new state to
//! every node, commit it once a publish quorum accepted, and finish once
//! every node applied it or dropped out (`Publication` and the parts of
//! `Coordinator.CoordinatorPublication` and
//! `PublicationTransportHandler.PublicationContext` that decide, not
//! send).
//!
//! Sans-IO. The host sends each [`Effect`] and feeds back the answers:
//! [`Publication::publish_response`], [`Publication::publish_failed`],
//! [`Publication::commit_response`]; [`Publication::faulty`] for a node
//! found faulty mid-round (the Java passes the followers checker's faulty
//! nodes only to `start`, which this does too); [`Publication::cancel`] when
//! `cluster.publish.timeout` fires. The local node is a target like any
//! other: the host hands it the publication and the commit in process and
//! applies the state only once the round [`Effect::Finished`].
//!
//! Each node gets a diff on the previous state when it was in the previous
//! state and no global block disables state persistence, else the whole
//! state; a diff the node refuses as incompatible is sent again whole.

mod bodies;
mod effects;
mod target;

pub use bodies::{Bodies, ValidationBody};
pub use effects::{Coordination, Effect, Finished, Form, SendFailure};
pub use target::TargetState;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::{ApplyCommitRequest, Join, PublishWithJoinResponse};
use oss_stock_manager::VoteCollection;
use oss_transport::node::DiscoveryNode;

use target::Target;

/// One publication round.
pub struct Publication {
    term: i64,
    version: i64,
    started_ms: u64,
    targets: Vec<Target>,
    /// Per target, whether it may get a diff.
    diffable: Vec<bool>,
    local: usize,
    local_error: Option<String>,
    commit: Option<ApplyCommitRequest>,
    joins: Vec<Join>,
    cancelled: bool,
    completed: bool,
    finished: bool,
    finished_ok: bool,
}

impl Publication {
    /// A round publishing `state`, which follows `previous`, from `local`.
    /// The targets are the state's nodes, cluster managers first.
    ///
    /// # Errors
    ///
    /// When `local` is not one of the state's nodes.
    pub fn new(
        state: &ClusterState,
        previous: &ClusterState,
        local: &DiscoveryNode,
        now_ms: u64,
    ) -> Result<Self, String> {
        let nodes = || state.nodes.nodes.iter().map(|(_, node)| node);
        let managers = nodes().filter(|node| is_cluster_manager_eligible(node));
        let others = nodes().filter(|node| !is_cluster_manager_eligible(node));
        // ALLOC: one target per node of the published state.
        let targets: Vec<Target> = managers.chain(others).cloned().map(Target::new).collect();
        let Some(local) = targets.iter().position(|t| t.is(local)) else {
            return Err(format!(
                "the local node [{}] is not in the published state",
                local.id
            ));
        };
        let whole = previous
            .blocks
            .global
            .as_slice()
            .iter()
            .any(|b| b.disable_state_persistence);
        let diffable = targets
            .iter()
            .map(|t| {
                !whole
                    && previous
                        .nodes
                        .nodes
                        .get(&t.node.id)
                        .is_some_and(|n| t.is(n))
            })
            .collect();
        Ok(Self {
            term: state.metadata.coordination.term,
            version: state.version,
            started_ms: now_ms,
            targets,
            diffable,
            local,
            local_error: None,
            commit: None,
            joins: Vec::new(),
            cancelled: false,
            completed: false,
            finished: false,
            finished_ok: false,
        })
    }

    /// The published state's term.
    pub fn term(&self) -> i64 {
        self.term
    }

    /// The published state's version.
    pub fn version(&self) -> i64 {
        self.version
    }

    /// Whether a publish quorum accepted.
    pub fn is_committed(&self) -> bool {
        self.commit.is_some()
    }

    /// Whether every target is done, or the round was cancelled.
    pub fn is_completed(&self) -> bool {
        self.completed
    }

    /// The nodes that applied the state.
    pub fn completed_nodes(&self) -> Vec<DiscoveryNode> {
        self.targets
            .iter()
            .filter(|t| t.state == TargetState::AppliedCommit)
            .map(|t| t.node.clone())
            .collect()
    }

    /// The nodes still in the round and where each stands, for the
    /// `cluster.publish.info_timeout` log line (`logIncompleteNodes`).
    pub fn incomplete(&self) -> Vec<(&DiscoveryNode, TargetState)> {
        self.targets
            .iter()
            .filter(|t| t.is_active())
            .map(|t| (&t.node, t.state))
            .collect()
    }

    /// `start`: fails the `faulty` nodes, then sends the state to the rest.
    pub fn start(
        &mut self,
        faulty: &[DiscoveryNode],
        coordination: &impl Coordination,
    ) -> Vec<Effect> {
        // ALLOC: at most two effects per target.
        let mut effects = Vec::new();
        for node in faulty {
            self.fail_faulty(node, coordination, &mut effects);
        }
        self.on_possible_commit_failure(coordination, &mut effects);
        for index in 0..self.targets.len() {
            let Some(target) = self.targets.get_mut(index) else {
                continue;
            };
            if target.state != TargetState::NotStarted {
                continue;
            }
            target.state = TargetState::SentPublishRequest;
            let diff = self.diffable.get(index).copied().unwrap_or(false);
            target.sent_diff = diff;
            let form = if diff { Form::Diff } else { Form::Full };
            effects.push(Effect::Publish {
                to: target.node.clone(),
                form,
            });
        }
        effects
    }

    /// `onFaultyNode`: the followers checker dropped `node`.
    pub fn faulty(
        &mut self,
        node: &DiscoveryNode,
        coordination: &impl Coordination,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        self.fail_faulty(node, coordination, &mut effects);
        self.on_possible_completion(&mut effects);
        effects
    }

    /// `cancel`: the publish timeout fired. Before the commit every node
    /// still in the round fails; after it the round ends without waiting.
    pub fn cancel(&mut self, reason: &str) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.completed {
            return effects;
        }
        self.cancelled = true;
        if self.commit.is_none() {
            let error = format!("publication cancelled before committing: {reason}");
            self.fail_active(&error, &mut effects);
        }
        self.on_possible_completion(&mut effects);
        effects
    }

    /// A node's answer to the state: it accepted, with its vote if it has
    /// one for this manager.
    pub fn publish_response(
        &mut self,
        from: &DiscoveryNode,
        response: PublishWithJoinResponse,
        coordination: &mut impl Coordination,
        now_ms: u64,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(index) = self.find(from, TargetState::SentPublishRequest) else {
            return effects;
        };
        match response.join {
            Some(join) if self.finished_ok => effects.push(Effect::Join(Box::new(join))),
            // ALLOC: at most one vote per target; one kept after a failed
            // round is never handed back, as the host is a candidate.
            Some(join) => self.joins.push(join),
            None => effects.push(Effect::MissingJoin(from.clone())),
        }
        self.set_state(index, TargetState::WaitingForQuorum);
        if self.commit.is_some() {
            self.send_commit(index, &mut effects);
            return effects;
        }
        match coordination.handle_publish_response(from, response.publish) {
            Ok(None) => {}
            Ok(Some(commit)) => {
                self.commit = Some(commit);
                let elapsed_ms = now_ms.saturating_sub(self.started_ms);
                effects.push(Effect::Committed { elapsed_ms });
                for waiting in 0..self.targets.len() {
                    if self.state(waiting) == Some(TargetState::WaitingForQuorum) {
                        self.send_commit(waiting, &mut effects);
                    }
                }
            }
            Err(error) => {
                self.set_failed(index, error, &mut effects);
                self.on_possible_commit_failure(coordination, &mut effects);
            }
        }
        effects
    }

    /// Sending the state to a node failed. A refused diff is sent again
    /// whole; any other failure drops the node from the round.
    pub fn publish_failed(
        &mut self,
        from: &DiscoveryNode,
        failure: SendFailure,
        coordination: &impl Coordination,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(index) = self.find(from, TargetState::SentPublishRequest) else {
            return effects;
        };
        let Some(target) = self.targets.get_mut(index) else {
            return effects;
        };
        let error = match failure {
            SendFailure::Incompatible(_) if target.sent_diff => {
                target.sent_diff = false;
                effects.push(Effect::Publish {
                    to: target.node.clone(),
                    form: Form::Full,
                });
                return effects;
            }
            SendFailure::Incompatible(error) | SendFailure::Other(error) => error,
        };
        self.set_failed(index, error, &mut effects);
        self.on_possible_commit_failure(coordination, &mut effects);
        effects
    }

    /// A node's answer to the commit: applied, or why not.
    pub fn commit_response(
        &mut self,
        from: &DiscoveryNode,
        result: Result<(), String>,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Some(index) = self.find(from, TargetState::SentApplyCommit) else {
            return effects;
        };
        match result {
            Ok(()) => {
                self.set_state(index, TargetState::AppliedCommit);
                self.ack(index, None, &mut effects);
            }
            Err(error) => self.set_failed(index, error, &mut effects),
        }
        self.on_possible_completion(&mut effects);
        effects
    }

    fn find(&self, node: &DiscoveryNode, state: TargetState) -> Option<usize> {
        self.targets
            .iter()
            .position(|t| t.is(node) && t.state == state)
    }

    fn state(&self, index: usize) -> Option<TargetState> {
        self.targets.get(index).map(|t| t.state)
    }

    fn set_state(&mut self, index: usize, state: TargetState) {
        if let Some(target) = self.targets.get_mut(index) {
            target.state = state;
        }
    }

    fn send_commit(&mut self, index: usize, effects: &mut Vec<Effect>) {
        let (Some(commit), Some(target)) = (&self.commit, self.targets.get_mut(index)) else {
            return;
        };
        target.state = TargetState::SentApplyCommit;
        effects.push(Effect::Commit {
            to: target.node.clone(),
            commit: Box::new(commit.clone()),
        });
    }

    fn fail_faulty(
        &mut self,
        node: &DiscoveryNode,
        coordination: &impl Coordination,
        effects: &mut Vec<Effect>,
    ) {
        let Some(index) = self
            .targets
            .iter()
            .position(|t| t.is(node) && t.is_active())
        else {
            return;
        };
        self.set_failed(index, "faulty node".to_owned(), effects);
        self.on_possible_commit_failure(coordination, effects);
    }

    fn fail_active(&mut self, error: &str, effects: &mut Vec<Effect>) {
        for index in 0..self.targets.len() {
            if self.targets.get(index).is_some_and(Target::is_active) {
                self.set_failed(index, error.to_owned(), effects);
            }
        }
    }

    fn set_failed(&mut self, index: usize, error: String, effects: &mut Vec<Effect>) {
        self.set_state(index, TargetState::Failed);
        self.ack(index, Some(error), effects);
    }

    /// `ackOnce`: the local node's ack settles the round's result, any
    /// other node's is the host's to hear.
    fn ack(&mut self, index: usize, error: Option<String>, effects: &mut Vec<Effect>) {
        let Some(target) = self.targets.get_mut(index) else {
            return;
        };
        if !target.take_ack() {
            return;
        }
        if index == self.local {
            self.local_error = error;
            self.maybe_finish(effects);
        } else {
            effects.push(Effect::NodeAck {
                node: target.node.clone(),
                error,
            });
        }
    }

    /// `onPossibleCommitFailure`: before the commit, a round whose live
    /// targets cannot make a publish quorum fails.
    fn on_possible_commit_failure(
        &mut self,
        coordination: &impl Coordination,
        effects: &mut Vec<Effect>,
    ) {
        if self.commit.is_none() {
            let mut possible = VoteCollection::new();
            for target in self.targets.iter().filter(|t| t.may_commit_in_future()) {
                possible.add_vote(&target.node);
            }
            if !coordination.is_publish_quorum(&possible) {
                self.fail_active("non-failed nodes do not form a quorum", effects);
            }
        }
        self.on_possible_completion(effects);
    }

    fn on_possible_completion(&mut self, effects: &mut Vec<Effect>) {
        if self.completed || (!self.cancelled && self.targets.iter().any(Target::is_active)) {
            return;
        }
        self.completed = true;
        self.maybe_finish(effects);
    }

    /// The round finishes once it is complete and the local node acked,
    /// which can come after the completion when the round was cancelled
    /// after its commit (`localNodeAckEvent`).
    fn maybe_finish(&mut self, effects: &mut Vec<Effect>) {
        let local_pending = self.targets.get(self.local).is_some_and(|t| t.ack_pending);
        if self.finished || !self.completed || local_pending {
            return;
        }
        self.finished = true;
        let result = match (&self.commit, self.local_error.take()) {
            (Some(_), None) => Ok(()),
            (None, None) => Err("not committed".to_owned()),
            (_, Some(error)) => Err(error),
        };
        let joins = std::mem::take(&mut self.joins);
        self.finished_ok = result.is_ok();
        let joins = if self.finished_ok { joins } else { Vec::new() };
        effects.push(Effect::Finished(Finished { result, joins }));
    }
}
