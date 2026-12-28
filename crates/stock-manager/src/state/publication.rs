//! Publication in `CoordinationState`: the client value, publish
//! requests and responses, and the commit.

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::{ApplyCommitRequest, PublishResponse};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use super::{CoordinationError, CoordinationState, ZEN1_BWC_TERM, reject, term_of};
use crate::persisted::PersistedState;
use crate::strategy::ElectionStrategy;
use crate::voting::VoteCollection;

impl<P: PersistedState, S: ElectionStrategy> CoordinationState<P, S> {
    /// `handleClientValue`: `state` becomes the value to publish.
    ///
    /// # Errors
    ///
    /// A rejection when the election is not won, the previous value is not
    /// accepted yet, the term differs, the version is not newer, a second
    /// reconfiguration starts during one, the join votes lack a quorum of
    /// the new configuration, or the committed configuration changes.
    pub fn handle_client_value(&mut self, state: &ClusterState) -> Result<(), CoordinationError> {
        if !self.election_won {
            return reject("election not won".to_owned());
        }
        if self.last_published_version != self.last_accepted_version() {
            return reject(
                "cannot start publishing next value before accepting previous one".to_owned(),
            );
        }
        if term_of(state) != self.current_term() {
            return reject(format!(
                "incoming term {} does not match current term {}",
                term_of(state),
                self.current_term()
            ));
        }
        if state.version <= self.last_published_version {
            return reject(format!(
                "incoming cluster state version {} lower or equal to last published version {}",
                state.version, self.last_published_version
            ));
        }
        let new_config = &state.metadata.coordination.last_accepted;
        if new_config != self.last_accepted_configuration()
            && self.last_committed_configuration() != self.last_accepted_configuration()
        {
            return reject("only allow reconfiguration while not already reconfiguring".to_owned());
        }
        if !self.join_votes_have_quorum_for(new_config) {
            return reject(
                "only allow reconfiguration if joinVotes have quorum for new config".to_owned(),
            );
        }
        if &state.metadata.coordination.last_committed != self.last_committed_configuration() {
            return reject("last committed configuration should not change".to_owned());
        }
        self.last_published_version = state.version;
        self.last_published_configuration = new_config.clone();
        self.publish_votes = VoteCollection::new();
        Ok(())
    }

    /// `handlePublishRequest`: accepts `state`, persisted, and answers.
    ///
    /// # Errors
    ///
    /// A rejection for another term, or a version not above the last
    /// accepted in the same term; a failed write, after which nothing may
    /// be answered.
    pub fn handle_publish_request(
        &mut self,
        state: ClusterState,
    ) -> Result<PublishResponse, CoordinationError> {
        let term = term_of(&state);
        if term != self.current_term() {
            return reject(format!(
                "incoming term {term} does not match current term {}",
                self.current_term()
            ));
        }
        if term == self.last_accepted_term() && state.version <= self.last_accepted_version() {
            // The Java compares the manager nodes by ephemeral id; a Zen1
            // term exists only in a cluster upgraded from 6.x, so ids do.
            let zen1_new_manager = term == ZEN1_BWC_TERM
                && state.nodes.cluster_manager != self.last_accepted().nodes.cluster_manager;
            if !zen1_new_manager {
                return reject(format!(
                    "incoming version {} lower or equal to current version {}",
                    state.version,
                    self.last_accepted_version()
                ));
            }
        }
        let response = PublishResponse {
            term,
            version: state.version,
        };
        self.persisted.set_last_accepted(state)?;
        Ok(response)
    }

    /// `handlePublishResponse`: counts `source`'s acceptance, and gives the
    /// commit to send once the publish votes are a quorum.
    ///
    /// # Errors
    ///
    /// A rejection when the election is not won, or the term or version is
    /// not the one published.
    pub fn handle_publish_response(
        &mut self,
        source: &DiscoveryNode,
        response: PublishResponse,
    ) -> Result<Option<ApplyCommitRequest>, CoordinationError> {
        if !self.election_won {
            return reject("election not won".to_owned());
        }
        if response.term != self.current_term() {
            return reject(format!(
                "incoming term {} does not match current term {}",
                response.term,
                self.current_term()
            ));
        }
        if response.version != self.last_published_version {
            return reject(format!(
                "incoming version {} does not match current version {}",
                response.version, self.last_published_version
            ));
        }
        self.publish_votes.add_vote(source);
        if !self.is_publish_quorum(&self.publish_votes) {
            return Ok(None);
        }
        Ok(Some(ApplyCommitRequest {
            parent: TaskId::EMPTY,
            source: self.local.clone(),
            term: response.term,
            version: response.version,
        }))
    }

    /// `handleCommit`: the last accepted state is committed, persisted.
    ///
    /// # Errors
    ///
    /// A rejection when the term is not the current or the last accepted
    /// one, or the version is not the last accepted; a failed write.
    pub fn handle_commit(&mut self, term: i64, version: i64) -> Result<(), CoordinationError> {
        if term != self.current_term() {
            return reject(format!(
                "incoming term {term} does not match current term {}",
                self.current_term()
            ));
        }
        if term != self.last_accepted_term() {
            return reject(format!(
                "incoming term {term} does not match last accepted term {}",
                self.last_accepted_term()
            ));
        }
        if version != self.last_accepted_version() {
            return reject(format!(
                "incoming version {version} does not match current version {}",
                self.last_accepted_version()
            ));
        }
        self.persisted.mark_last_accepted_committed()?;
        Ok(())
    }
}
