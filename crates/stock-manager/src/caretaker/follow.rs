//! The caretaker as a follower: publications, commits and checks from
//! another manager, and pre-votes asked of it.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::{
    ApplyCommitRequest, Join, PublishResponse, PublishWithJoinResponse, Rejection,
};
use oss_transport::node::DiscoveryNode;

use super::{Caretaker, Mode};
use crate::persisted::PersistedState;
use crate::prevote::{PreVoteAnswerer, PreVoteRequest, PreVoteResponse, node_text};
use crate::state::{CoordinationError, term_of};
use crate::strategy::ElectionStrategy;

impl<P: PersistedState, S: ElectionStrategy> Caretaker<P, S> {
    /// `ensureTermAtLeast`: a term above this node's is joined, the vote
    /// for `source` kept as the last join.
    fn ensure_term_at_least(
        &mut self,
        source: &DiscoveryNode,
        term: i64,
    ) -> Result<(), CoordinationError> {
        self.max_term_seen = self.max_term_seen.max(term);
        if self.coordination.current_term() < term {
            let join = self.coordination.handle_start_join(source, term)?;
            self.last_join = Some(join);
            self.become_candidate();
        }
        Ok(())
    }

    fn follow(&mut self, leader: &DiscoveryNode) {
        self.mode = Mode::Follower(Box::new(leader.clone()));
        self.round = None;
        self.published = None;
        self.standing_held = false;
    }

    /// `handlePublishRequest`: a publication from another manager is
    /// accepted and that manager followed. A newer term is joined first,
    /// and the vote for the publisher in its term rides along.
    ///
    /// # Errors
    ///
    /// A state of another committed cluster UUID, the coordination
    /// state's refusal, or a failed write; nothing is answered.
    pub fn publish_request(
        &mut self,
        source: &DiscoveryNode,
        state: ClusterState,
    ) -> Result<PublishWithJoinResponse, CoordinationError> {
        let local = &self.coordination.last_accepted().metadata;
        if local.cluster_uuid_committed && local.cluster_uuid != state.metadata.cluster_uuid {
            return Err(CoordinationError::Rejected(Rejection::coordination(
                format!(
                    "received cluster state from {} with a different cluster uuid {} than local cluster uuid {}, rejecting",
                    node_text(source),
                    state.metadata.cluster_uuid,
                    local.cluster_uuid
                ),
            )));
        }
        let term = term_of(&state);
        self.ensure_term_at_least(source, term)?;
        let publish = self.coordination.handle_publish_request(state)?;
        if source.id != self.local.id {
            self.follow(source);
        }
        Ok(PublishWithJoinResponse {
            publish,
            join: self.join_for(source, term),
        })
    }

    /// `joinWithDestination`: the last vote, when it is for `leader` in
    /// `term`, so a vote lost on the way is sent again.
    fn join_for(&self, leader: &DiscoveryNode, term: i64) -> Option<Join> {
        self.last_join
            .as_ref()
            .filter(|join| join.targets(leader) && join.term == term)
            .cloned()
    }

    /// A commit from the followed manager.
    ///
    /// # Errors
    ///
    /// The coordination state's refusal, or a failed write.
    pub fn apply_commit(&mut self, commit: &ApplyCommitRequest) -> Result<(), CoordinationError> {
        self.coordination.handle_commit(commit.term, commit.version)
    }

    /// `onFollowerCheckRequest`: a manager's check in `term`. A newer term
    /// is joined; a node that accepted nothing of the term yet follows the
    /// sender; a follower answers; anything else is refused.
    ///
    /// # Errors
    ///
    /// A term other than this node's, a check while not following, or a
    /// failed write.
    pub fn follower_check(
        &mut self,
        sender: &DiscoveryNode,
        term: i64,
    ) -> Result<(), CoordinationError> {
        self.ensure_term_at_least(sender, term)?;
        let request = format!(
            "FollowerCheckRequest{{term={term}, sender={}}}",
            node_text(sender)
        );
        let current = self.coordination.current_term();
        if current != term {
            return Err(CoordinationError::Rejected(Rejection::coordination(
                format!("onFollowerCheckRequest: current term is [{current}], rejecting {request}"),
            )));
        }
        if self.coordination.last_accepted_term() < current {
            self.follow(sender);
            return Ok(());
        }
        if matches!(self.mode, Mode::Follower(_)) {
            return Ok(());
        }
        Err(CoordinationError::Rejected(Rejection::coordination(
            format!(
                "onFollowerCheckRequest: received check from faulty cluster-manager, rejecting {request}"
            ),
        )))
    }

    /// `handlePreVoteRequest`: the answer, with the asker's term noted.
    /// A follower answers only its leader; a leader only itself.
    ///
    /// # Errors
    ///
    /// The Java's refusal while another node leads.
    pub fn pre_vote_request(
        &mut self,
        request: &PreVoteRequest,
    ) -> Result<PreVoteResponse, Rejection> {
        self.max_term_seen = self.max_term_seen.max(request.current_term);
        let leader = match &self.mode {
            Mode::Follower(leader) => Some((**leader).clone()),
            Mode::Leader => Some(self.local.clone()),
            Mode::Candidate => None,
        };
        PreVoteAnswerer::new(self.pre_vote_response(), leader).answer(request)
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
