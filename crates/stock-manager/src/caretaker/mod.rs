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
//! next term to every node, managers first. Once every node accepted the
//! same state, the Java node's election can succeed.
//!
//! Sans-IO: the host feeds messages and the election timer, sends the
//! [`Effect`]s, and answers pre-votes and leader checks itself.

mod effects;

pub use effects::Effect;

use std::collections::VecDeque;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::wire::{
    ApplyCommitRequest, Join, PublishResponse, PublishWithJoinResponse, StartJoinRequest,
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
    /// It won and is publishing its first state.
    Leader,
    /// It follows `0`.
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
            standing_held: false,
            new_uuid,
            effects: VecDeque::new(),
        }
    }

    /// The coordination state.
    pub fn coordination(&self) -> &CoordinationState<P, S> {
        &self.coordination
    }

    /// Where it is.
    pub fn mode(&self) -> &Mode {
        &self.mode
    }

    /// Whether it holds off standing after an abdication, until a manager
    /// is followed or [`Self::release_standing`] is called.
    pub fn standing_held(&self) -> bool {
        self.standing_held
    }

    /// Lets it stand again after an abdication found no manager.
    pub fn release_standing(&mut self) {
        self.standing_held = false;
    }

    /// The next effect to carry out.
    pub fn poll(&mut self) -> Option<Effect> {
        self.effects.pop_front()
    }

    /// The cluster-manager-eligible nodes the host's discovery found,
    /// this node excluded.
    pub fn discovered(&mut self, nodes: Vec<DiscoveryNode>) {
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
    pub fn election_due(&mut self) {
        if self.mode != Mode::Candidate || self.standing_held || !self.may_win() {
            return;
        }
        let round = PreVotingRound::new(
            self.local.clone(),
            self.coordination.last_accepted(),
            self.coordination.current_term(),
        );
        let request = round.request();
        self.round = Some(round);
        for node in &self.discovered {
            self.effects.push_back(Effect::PreVote {
                to: node.clone(),
                request: Box::new(request.clone()),
            });
        }
        let own = self.pre_vote_response();
        let local = self.local.clone();
        self.pre_vote_answer(&local, own);
    }

    /// `nodeMayWinElection`: the node is in a voting configuration.
    fn may_win(&self) -> bool {
        let id = &self.local.id;
        self.coordination
            .last_committed_configuration()
            .contains(id)
            || self.coordination.last_accepted_configuration().contains(id)
    }

    /// A pre-vote answer arrived. On a quorum, a start-join in the next
    /// term goes to every discovered node and to this node.
    pub fn pre_vote_answer(&mut self, sender: &DiscoveryNode, response: PreVoteResponse) {
        self.max_term_seen = self.max_term_seen.max(response.current_term);
        let own = self.pre_vote_response();
        let Some(round) = self.round.as_mut() else {
            return;
        };
        let step = round.handle(sender, response, own, self.coordination.strategy());
        if step != RoundStep::StartElection || self.mode != Mode::Candidate {
            return;
        }
        let request = StartJoinRequest {
            parent: TaskId::EMPTY,
            source: self.local.clone(),
            term: self.next_term(),
        };
        for node in &self.discovered {
            self.effects.push_back(Effect::StartJoin {
                to: node.clone(),
                request: Box::new(request.clone()),
            });
        }
        // This node's own vote; a refusal only means a newer term won.
        self.start_join(&request).ok();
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

    fn become_candidate(&mut self) {
        if self.mode != Mode::Candidate {
            self.mode = Mode::Candidate;
        }
        self.published = None;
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
            self.become_candidate();
            self.join(&own)?;
        }
        if self.coordination.election_won() {
            if self.coordination.handle_join(join).unwrap_or(false) {
                self.remember_joiner(&join.source);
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
        // ALLOC: every node of the state but this one.
        let to: Vec<DiscoveryNode> = state
            .nodes
            .nodes
            .iter()
            .map(|(_, node)| node.clone())
            .filter(|node| node.id != self.local.id)
            .collect();
        self.effects.push_back(Effect::Publish {
            to,
            state: Box::new(state.clone()),
        });
        // ALLOC: the published state, kept to address the commit.
        self.published = Some(state.clone());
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

    /// A node accepted the publication. On a quorum the state is committed
    /// here and the commit goes to every node; then the role is handed on.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal of the response.
    pub fn publish_response(
        &mut self,
        sender: &DiscoveryNode,
        response: PublishWithJoinResponse,
    ) -> Result<(), CoordinationError> {
        if let Some(join) = &response.join {
            // A vote for this term that arrives with the acceptance.
            self.join(join).ok();
        }
        if self.mode != Mode::Leader {
            return Ok(());
        }
        let Some(commit) = self
            .coordination
            .handle_publish_response(sender, response.publish)?
        else {
            return Ok(());
        };
        self.commit_and_abdicate(&commit)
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
        let others = |node: &DiscoveryNode| node.id != self.local.id;
        // ALLOC: every node of the state but this one.
        let to: Vec<DiscoveryNode> = state
            .nodes
            .nodes
            .iter()
            .map(|(_, node)| node.clone())
            .filter(|node| others(node))
            .collect();
        self.effects.push_back(Effect::Commit {
            to,
            commit: Box::new(ApplyCommitRequest {
                parent: TaskId::EMPTY,
                source: self.local.clone(),
                term: commit.term,
                version: commit.version,
            }),
        });
        self.abdicate(&state);
        Ok(())
    }

    /// `abdicateTo`: a Java manager-eligible node, in the voting
    /// configuration if one is, gets every node's vote in the next term.
    fn abdicate(&mut self, state: &ClusterState) {
        let voting = self.coordination.last_committed_configuration();
        let local_id = self.local.id.clone();
        let eligible =
            |node: &DiscoveryNode| node.id != local_id && is_cluster_manager_eligible(node);
        // ALLOC: one reference per node of the state.
        let nodes: Vec<&DiscoveryNode> = state.nodes.nodes.iter().map(|(_, node)| node).collect();
        let target = nodes
            .iter()
            .find(|node| eligible(node) && voting.contains(&node.id))
            .or_else(|| nodes.iter().find(|node| eligible(node)))
            .map(|node| (*node).clone());
        let Some(target) = target else {
            // No one to hand to: it stays leader of its published state.
            self.effects.push_back(Effect::NoAbdicationTarget);
            return;
        };
        let request = StartJoinRequest {
            parent: TaskId::EMPTY,
            source: target.clone(),
            term: self.next_term(),
        };
        // Managers first, as the Java's clusterManagersFirstStream.
        let mut order: Vec<&DiscoveryNode> = nodes
            .iter()
            .copied()
            .filter(|node| node.id != self.local.id)
            .collect();
        order.sort_by_key(|node| !is_cluster_manager_eligible(node));
        for node in order {
            self.effects.push_back(Effect::StartJoin {
                to: node.clone(),
                request: Box::new(request.clone()),
            });
        }
        self.effects.push_back(Effect::Abdicated {
            to: Box::new(target),
            term: request.term,
        });
        self.standing_held = true;
        // This node's own vote, for the new manager.
        self.start_join(&request).ok();
    }

    /// A publication from another manager: accepted, and that manager
    /// followed. A newer term is joined first, the vote riding along.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal; nothing is answered.
    pub fn publish_request(
        &mut self,
        source: &DiscoveryNode,
        state: ClusterState,
    ) -> Result<PublishWithJoinResponse, CoordinationError> {
        let term = term_of(&state);
        self.max_term_seen = self.max_term_seen.max(term);
        let mut join = None;
        if self.coordination.current_term() < term {
            join = Some(self.coordination.handle_start_join(source, term)?);
        }
        let publish = self.coordination.handle_publish_request(state)?;
        self.mode = Mode::Follower(Box::new(source.clone()));
        self.round = None;
        self.published = None;
        self.standing_held = false;
        Ok(PublishWithJoinResponse { publish, join })
    }

    /// A commit from the followed manager.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal.
    pub fn apply_commit(&mut self, commit: &ApplyCommitRequest) -> Result<(), CoordinationError> {
        self.coordination.handle_commit(commit.term, commit.version)
    }

    /// The followed manager failed its checks: back to candidate.
    pub fn leader_failed(&mut self) {
        if matches!(self.mode, Mode::Follower(_)) {
            self.mode = Mode::Candidate;
        }
    }

    /// The accepted term and version, as a publish response gives them.
    pub fn accepted(&self) -> PublishResponse {
        PublishResponse {
            term: self.coordination.last_accepted_term(),
            version: self.coordination.last_accepted_version(),
        }
    }
}
