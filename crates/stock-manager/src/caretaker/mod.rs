//! A caretaker cluster manager: a Rust node that stands, wins, publishes
//! its last accepted state in its own term and hands the role to a Java
//! node at once.
//!
//! A cluster-manager-eligible voter whose accepted state is fresher than
//! every Java node's would otherwise stall the cluster: a candidate
//! ignores fresher pre-votes and refuses fresher joins, so no Java node
//! can win while that voter never stands. The caretaker stands as the
//! Java's `Coordinator` does (pre-vote round, start-join to the
//! discovered nodes, joins), publishes the state `JoinTaskExecutor` would
//! build for a new manager, commits it on a publish quorum, then abdicates
//! as `Coordinator.abdicateTo` does: a start-join for a Java node in the
//! next term to every node, managers first. Once a quorum accepted the
//! same state, the Java node's election can succeed.
//!
//! Sans-IO: the host feeds messages and the election timer and sends the
//! [`Effect`]s. Its duties:
//!
//! - Call [`Caretaker::election_due`] when the election timer fires, and
//!   pass [`Caretaker::discovered`] every manager-eligible peer, in the
//!   voting configuration or not.
//! - Answer pre-votes through [`Caretaker::pre_vote_request`], follower
//!   checks through [`Caretaker::follower_check`] or a follower given the
//!   term back, and leader checks only while it is [`Mode::Leader`].
//! - Answer a join request once [`Caretaker::join`] returns `Ok`: as the
//!   Java's candidate, it runs no join validator before it is elected.
//! - Arm `cluster.publish.timeout` with each [`Effect::Publish`] and call
//!   [`Caretaker::publication_failed`] when it fires before the commit.
//! - Send each node's commit before its start-join: a commit of term `T`
//!   refused after a start-join of `T + 1` is harmless (the state is
//!   accepted, which is what the hand-over needs) but wasted.
//! - On a [`CoordinationError::Persist`], drop the caretaker and reopen
//!   the persisted state: nothing may be answered from it.
//!
//! Unlike the Java, the hand-over happens at the commit, not once every
//! node answered; the target is one of the nodes that accepted. With no
//! Java target the caretaker stays the manager of what it published and
//! takes no later joiner in: that is the full manager's work.

mod effects;
mod follow;

pub use effects::Effect;

use std::collections::VecDeque;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::{
    ApplyCommitRequest, Join, PublishWithJoinResponse, StartJoinRequest,
};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::elected::elected_state;
use crate::persisted::PersistedState;
use crate::prevote::{PreVoteResponse, PreVotingRound, RoundStep};
use crate::state::{CoordinationError, CoordinationState, term_of, version_or_metadata_version};
use crate::strategy::ElectionStrategy;

/// Where the caretaker is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// No manager known; it may stand.
    Candidate,
    /// It won and is publishing its first state, or stays the manager of
    /// it when no Java node could take the role.
    Leader,
    /// It follows this node.
    Follower(Box<DiscoveryNode>),
}

/// The caretaker over a coordination state.
pub struct Caretaker<P, S> {
    coordination: CoordinationState<P, S>,
    local: DiscoveryNode,
    mode: Mode,
    round: Option<PreVotingRound>,
    max_term_seen: i64,
    discovered: Vec<DiscoveryNode>,
    joiners: Vec<DiscoveryNode>,
    published: Option<ClusterState>,
    acked: Vec<DiscoveryNode>,
    last_join: Option<Join>,
    standing_held: bool,
    new_uuid: Box<dyn FnMut() -> String + Send>,
    effects: VecDeque<Effect>,
}

impl<P: PersistedState, S: ElectionStrategy> Caretaker<P, S> {
    /// A candidate over `coordination`; `new_uuid` draws a fresh state
    /// UUID for each published version.
    pub fn new(
        coordination: CoordinationState<P, S>,
        local: DiscoveryNode,
        new_uuid: Box<dyn FnMut() -> String + Send>,
    ) -> Self {
        let max_term_seen = coordination.current_term();
        Self {
            coordination,
            local,
            mode: Mode::Candidate,
            round: None,
            max_term_seen,
            discovered: Vec::new(),
            joiners: Vec::new(),
            published: None,
            acked: Vec::new(),
            last_join: None,
            standing_held: false,
            new_uuid,
            effects: VecDeque::new(),
        }
    }

    /// The coordination state.
    pub fn coordination(&self) -> &CoordinationState<P, S> {
        &self.coordination
    }

    /// The coordination state and its persisted state, back to the host.
    pub fn into_coordination(self) -> CoordinationState<P, S> {
        self.coordination
    }

    /// This node's last vote, which a follower sends again with its publish
    /// answer to that vote's target.
    pub fn last_join(&self) -> Option<&Join> {
        self.last_join.as_ref()
    }

    /// Where it is.
    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    /// Whether it holds off standing after an abdication, until it
    /// follows a manager or [`Self::release_standing`] is called.
    pub fn standing_held(&self) -> bool {
        self.standing_held
    }

    /// Lets it stand again after an abdication found no manager: the host
    /// calls it when the election timer has fired a few times since.
    pub fn release_standing(&mut self) {
        self.standing_held = false;
    }

    /// The next effect to carry out. The queue holds at most a few
    /// effects per node of the state.
    pub fn poll(&mut self) -> Option<Effect> {
        self.effects.pop_front()
    }

    /// The cluster-manager-eligible nodes the host's discovery found,
    /// this node excluded.
    pub fn discovered(&mut self, nodes: Vec<DiscoveryNode>) {
        // ALLOC: one entry per discovered peer.
        self.discovered = nodes
            .into_iter()
            .filter(|node| node.id != self.local.id && is_cluster_manager_eligible(node))
            .collect();
    }

    /// The response this node's pre-vote answer gives now.
    pub fn pre_vote_response(&self) -> PreVoteResponse {
        let accepted = self.coordination.last_accepted();
        PreVoteResponse {
            current_term: self.coordination.current_term(),
            last_accepted_term: term_of(accepted),
            last_accepted_version: version_or_metadata_version(accepted),
        }
    }

    /// The election timer fired: a candidate that may win starts a
    /// pre-vote round, counting its own answer first.
    ///
    /// # Errors
    ///
    /// A failed term write when this node is a quorum on its own.
    pub fn election_due(&mut self) -> Result<(), CoordinationError> {
        if self.mode != Mode::Candidate || self.standing_held || !self.may_win() {
            return Ok(());
        }
        let round = PreVotingRound::new(
            self.local.clone(),
            self.coordination.last_accepted(),
            self.coordination.current_term(),
        );
        let request = round.request();
        self.round = Some(round);
        for node in &self.discovered {
            // ALLOC: one request per discovered peer.
            self.effects.push_back(Effect::PreVote {
                to: node.clone(),
                request: Box::new(request.clone()),
            });
        }
        let own = self.pre_vote_response();
        let local = self.local.clone();
        self.pre_vote_answer(&local, own)
    }

    /// Narrower than the Java's `nodeMayWinElection`: the node is in a
    /// voting configuration. A node outside both and not excluded could
    /// win there; a caretaker does not stand for that.
    fn may_win(&self) -> bool {
        let id = &self.local.id;
        self.coordination
            .last_committed_configuration()
            .contains(id)
            || self.coordination.last_accepted_configuration().contains(id)
    }

    /// A pre-vote answer arrived. On a quorum, a start-join in the next
    /// term goes to every discovered node and to this node.
    ///
    /// # Errors
    ///
    /// A failed write of this node's own vote.
    pub fn pre_vote_answer(
        &mut self,
        sender: &DiscoveryNode,
        response: PreVoteResponse,
    ) -> Result<(), CoordinationError> {
        self.max_term_seen = self.max_term_seen.max(response.current_term);
        let own = self.pre_vote_response();
        let Some(round) = self.round.as_mut() else {
            return Ok(());
        };
        let step = round.handle(sender, response, own, self.coordination.strategy());
        if step != RoundStep::StartElection || self.mode != Mode::Candidate {
            return Ok(());
        }
        let request = StartJoinRequest {
            parent: TaskId::EMPTY,
            source: self.local.clone(),
            term: self.next_term(),
        };
        for node in &self.discovered {
            // ALLOC: one request per discovered peer.
            self.effects.push_back(Effect::StartJoin {
                to: node.clone(),
                request: Box::new(request.clone()),
            });
        }
        // This node's own vote; a refusal only means a newer term won.
        ignore_rejection(self.start_join(&request))
    }

    fn next_term(&self) -> i64 {
        self.coordination
            .current_term()
            .max(self.max_term_seen)
            .saturating_add(1)
    }

    /// `joinLeaderInTerm`: votes for the request's source in its term. The
    /// vote goes to the source, or is counted here when this node is it.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal; nothing is sent.
    pub fn start_join(&mut self, request: &StartJoinRequest) -> Result<(), CoordinationError> {
        self.max_term_seen = self.max_term_seen.max(request.term);
        let join = self
            .coordination
            .handle_start_join(&request.source, request.term)?;
        self.last_join = Some(join.clone());
        self.become_candidate();
        if request.source.id == self.local.id {
            self.join(&join)
        } else {
            self.effects.push_back(Effect::Join {
                to: request.source.clone(),
                join: Box::new(join),
            });
            Ok(())
        }
    }

    /// Moved to a new term: joiners and any publication are the old one's.
    fn become_candidate(&mut self) {
        self.mode = Mode::Candidate;
        self.published = None;
        self.acked.clear();
        self.joiners.clear();
    }

    /// A vote arrived. Winning the election makes this node the leader,
    /// which publishes its first state.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal of the vote.
    pub fn join(&mut self, join: &Join) -> Result<(), CoordinationError> {
        self.max_term_seen = self.max_term_seen.max(join.term);
        if self.coordination.current_term() < join.term {
            let local = self.local.clone();
            let own = self.coordination.handle_start_join(&local, join.term)?;
            self.last_join = Some(own.clone());
            self.become_candidate();
            self.join(&own)?;
        }
        if self.coordination.election_won() {
            // `handleJoinIgnoringExceptions`: only a refusal is ignored.
            match self.coordination.handle_join(join) {
                Ok(true) => self.remember_joiner(&join.source),
                Ok(false) | Err(CoordinationError::Rejected(_)) => {}
                Err(persist) => return Err(persist),
            }
            return Ok(());
        }
        if self.coordination.handle_join(join)? {
            self.remember_joiner(&join.source);
        }
        if self.coordination.election_won() && self.mode == Mode::Candidate {
            self.become_leader()?;
        }
        Ok(())
    }

    fn remember_joiner(&mut self, node: &DiscoveryNode) {
        if !self.joiners.iter().any(|known| known.id == node.id) {
            // ALLOC: one entry per voter of the term.
            self.joiners.push(node.clone());
        }
    }

    /// Publishes the first state of the term to every node in it, and
    /// accepts it here.
    fn become_leader(&mut self) -> Result<(), CoordinationError> {
        self.mode = Mode::Leader;
        if let Some(round) = self.round.as_mut() {
            round.close();
        }
        self.round = None;
        let elected = elected_state(
            self.coordination.last_accepted(),
            &self.local,
            self.coordination.current_term(),
            &self.joiners,
            (self.new_uuid)(),
        );
        if !elected.conflicts.is_empty() {
            self.effects
                .push_back(Effect::ConflictingJoiners(elected.conflicts));
        }
        let state = elected.state;
        self.coordination.handle_client_value(&state)?;
        self.effects.push_back(Effect::Publish {
            to: self.others(&state),
            state: Box::new(state.clone()),
        });
        // ALLOC: the published state, kept to address the commit.
        self.published = Some(state.clone());
        self.acked.clear();
        let own = self.coordination.handle_publish_request(state)?;
        let local = self.local.clone();
        self.publish_response(
            &local,
            PublishWithJoinResponse {
                publish: own,
                join: None,
            },
        )
    }

    /// Every node of `state` but this one.
    fn others(&self, state: &ClusterState) -> Vec<DiscoveryNode> {
        // ALLOC: one entry per node of the state.
        state
            .nodes
            .nodes
            .iter()
            .map(|(_, node)| node.clone())
            .filter(|node| node.id != self.local.id)
            .collect()
    }

    /// A node accepted the publication. On a quorum the state is committed
    /// here and the commit goes to every node; then the role is handed on.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal of the response, or a failed
    /// write.
    pub fn publish_response(
        &mut self,
        sender: &DiscoveryNode,
        response: PublishWithJoinResponse,
    ) -> Result<(), CoordinationError> {
        if let Some(join) = response.join.as_ref() {
            // `handleAssociatedJoin`: a vote of this term only.
            if join.term == self.coordination.current_term() {
                ignore_rejection(self.join(join))?;
            }
        }
        if self.mode != Mode::Leader || self.published.is_none() {
            return Ok(());
        }
        let commit = self
            .coordination
            .handle_publish_response(sender, response.publish)?;
        if !self.acked.iter().any(|node| node.id == sender.id) {
            // ALLOC: one entry per node of the published state.
            self.acked.push(sender.clone());
        }
        let Some(commit) = commit else {
            return Ok(());
        };
        self.commit_and_abdicate(&commit)
    }

    /// The publication timed out or failed before its commit: back to
    /// candidate, as the Java's failed publication makes its leader.
    pub fn publication_failed(&mut self) {
        if self.mode == Mode::Leader && self.published.is_some() {
            self.become_candidate();
        }
    }

    fn commit_and_abdicate(
        &mut self,
        commit: &ApplyCommitRequest,
    ) -> Result<(), CoordinationError> {
        self.coordination
            .handle_commit(commit.term, commit.version)?;
        let Some(state) = self.published.take() else {
            return Ok(());
        };
        self.effects.push_back(Effect::Commit {
            to: self.others(&state),
            commit: Box::new(ApplyCommitRequest {
                parent: TaskId::EMPTY,
                source: self.local.clone(),
                term: commit.term,
                version: commit.version,
            }),
        });
        self.abdicate(&state)
    }

    /// `abdicateTo`: a Java manager-eligible node that accepted the
    /// publication, in a voting configuration if one is, gets every
    /// node's vote in the next term, managers asked first.
    fn abdicate(&mut self, state: &ClusterState) -> Result<(), CoordinationError> {
        let Some(target) = self.abdication_target() else {
            // No one to hand to: it stays leader of its published state.
            self.effects.push_back(Effect::NoAbdicationTarget);
            return Ok(());
        };
        let request = StartJoinRequest {
            parent: TaskId::EMPTY,
            source: target.clone(),
            term: self.next_term(),
        };
        let mut order = self.others(state);
        // Managers first, as the Java's clusterManagersFirstStream.
        order.sort_by_key(|node| !is_cluster_manager_eligible(node));
        // This node's own vote for the new manager, durable before any
        // start-join leaves.
        self.start_join(&request)?;
        for node in order {
            // ALLOC: one request per node of the state.
            self.effects.push_back(Effect::StartJoin {
                to: node,
                request: Box::new(request.clone()),
            });
        }
        self.effects.push_back(Effect::Abdicated {
            to: Box::new(target),
            term: request.term,
        });
        self.standing_held = true;
        Ok(())
    }

    fn abdication_target(&self) -> Option<DiscoveryNode> {
        let committed = self.coordination.last_committed_configuration();
        let accepted = self.coordination.last_accepted_configuration();
        let eligible =
            |node: &&DiscoveryNode| node.id != self.local.id && is_cluster_manager_eligible(node);
        self.acked
            .iter()
            .filter(eligible)
            .find(|node| committed.contains(&node.id) || accepted.contains(&node.id))
            .or_else(|| self.acked.iter().find(eligible))
            .cloned()
    }
}

/// A rejection is the peer's answer and changes nothing here; a failed
/// write is not.
fn ignore_rejection(result: Result<(), CoordinationError>) -> Result<(), CoordinationError> {
    match result {
        Err(CoordinationError::Rejected(_)) => Ok(()),
        other => other,
    }
}
