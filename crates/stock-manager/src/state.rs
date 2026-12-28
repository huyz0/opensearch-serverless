//! `CoordinationState`: the voting rules of a cluster-manager-eligible
//! node.
//!
//! Ported from `CoordinationState` at 3.10.0, without the remote cluster
//! state (`handlePrePublish`, `handlePreCommit` and the remote persisted
//! state), which a document-replication cluster does not use. Two Java
//! assertions are rejections here: a join for another node, and a client
//! value that changes the committed configuration.

use std::fmt;

use oss_stock_cluster_state::{ClusterState, Set};
use oss_stock_coordination::wire::{ApplyCommitRequest, Join, PublishResponse, Rejection};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::persisted::{PersistError, PersistedState};
use crate::strategy::{ElectionStrategy, LocalTerms};
use crate::voting::VoteCollection;

/// `Coordinator.ZEN1_BWC_TERM`: a state of this term orders by its
/// metadata version.
pub const ZEN1_BWC_TERM: i64 = 0;

/// Why a coordination step did not happen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinationError {
    /// The step breaks a rule; the peer gets this exception.
    Rejected(Rejection),
    /// The step's write did not become durable; nothing may be answered.
    Persist(PersistError),
}

impl fmt::Display for CoordinationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rejected(rejection) => f.write_str(&rejection.message),
            Self::Persist(error) => write!(f, "failed to persist: {error}"),
        }
    }
}

impl std::error::Error for CoordinationError {}

impl From<PersistError> for CoordinationError {
    fn from(error: PersistError) -> Self {
        Self::Persist(error)
    }
}

fn reject<T>(message: String) -> Result<T, CoordinationError> {
    Err(CoordinationError::Rejected(Rejection::coordination(
        message,
    )))
}

/// A state's term: its coordination metadata's.
pub fn term_of(state: &ClusterState) -> i64 {
    state.metadata.coordination.term
}

/// `getVersionOrMetadataVersion`.
pub fn version_or_metadata_version(state: &ClusterState) -> i64 {
    if term_of(state) == ZEN1_BWC_TERM {
        state.metadata.version
    } else {
        state.version
    }
}

/// The coordination state of a cluster-manager-eligible node.
pub struct CoordinationState<P, S> {
    local: DiscoveryNode,
    strategy: S,
    persisted: P,
    join_votes: VoteCollection,
    started_join_since_last_reboot: bool,
    election_won: bool,
    last_published_version: i64,
    last_published_configuration: Set<String>,
    publish_votes: VoteCollection,
}

impl<P: PersistedState, S: ElectionStrategy> CoordinationState<P, S> {
    /// A node just started, over what it persisted.
    pub fn new(local: DiscoveryNode, persisted: P, strategy: S) -> Self {
        let last_published_configuration = persisted
            .last_accepted()
            .metadata
            .coordination
            .last_accepted
            .clone();
        Self {
            local,
            strategy,
            persisted,
            join_votes: VoteCollection::new(),
            started_join_since_last_reboot: false,
            election_won: false,
            last_published_version: 0,
            last_published_configuration,
            publish_votes: VoteCollection::new(),
        }
    }

    /// The persisted state.
    pub fn persisted(&self) -> &P {
        &self.persisted
    }

    /// Gives the persisted state back, as a restart would find it.
    pub fn into_persisted(self) -> P {
        self.persisted
    }

    /// `getCurrentTerm`.
    pub fn current_term(&self) -> i64 {
        self.persisted.current_term()
    }

    /// `getLastAcceptedState`.
    pub fn last_accepted(&self) -> &ClusterState {
        self.persisted.last_accepted()
    }

    /// `getLastAcceptedTerm`.
    pub fn last_accepted_term(&self) -> i64 {
        term_of(self.last_accepted())
    }

    /// `getLastAcceptedVersion`.
    pub fn last_accepted_version(&self) -> i64 {
        self.last_accepted().version
    }

    /// `getLastCommittedConfiguration`.
    pub fn last_committed_configuration(&self) -> &Set<String> {
        &self.last_accepted().metadata.coordination.last_committed
    }

    /// `getLastAcceptedConfiguration`.
    pub fn last_accepted_configuration(&self) -> &Set<String> {
        &self.last_accepted().metadata.coordination.last_accepted
    }

    /// `getLastPublishedVersion`.
    pub fn last_published_version(&self) -> i64 {
        self.last_published_version
    }

    /// `electionWon`.
    pub fn election_won(&self) -> bool {
        self.election_won
    }

    /// The join votes of the current term.
    pub fn join_votes(&self) -> &VoteCollection {
        &self.join_votes
    }

    fn local_terms(&self) -> LocalTerms {
        LocalTerms {
            current_term: self.current_term(),
            accepted_term: self.last_accepted_term(),
            accepted_version: self.last_accepted_version(),
        }
    }

    /// `isElectionQuorum`.
    pub fn is_election_quorum(&self, votes: &VoteCollection) -> bool {
        self.strategy.is_election_quorum(
            &self.local,
            self.local_terms(),
            self.last_committed_configuration(),
            self.last_accepted_configuration(),
            votes,
        )
    }

    /// `isPublishQuorum`.
    pub fn is_publish_quorum(&self, votes: &VoteCollection) -> bool {
        votes.is_quorum(self.last_committed_configuration())
            && votes.is_quorum(&self.last_published_configuration)
    }

    /// `containsJoinVoteFor`.
    pub fn contains_join_vote_for(&self, node: &DiscoveryNode) -> bool {
        self.join_votes.contains_vote_for(node)
    }

    /// `containsJoin`.
    pub fn contains_join(&self, join: &Join) -> bool {
        self.join_votes.joins().contains(join)
    }

    /// `joinVotesHaveQuorumFor`.
    pub fn join_votes_have_quorum_for(&self, configuration: &Set<String>) -> bool {
        self.join_votes.is_quorum(configuration)
    }

    /// `setInitialState`: the bootstrap state, accepted only while no
    /// configuration was ever accepted.
    ///
    /// # Errors
    ///
    /// A rejection once a configuration is accepted; a failed write.
    pub fn set_initial_state(&mut self, initial: ClusterState) -> Result<(), CoordinationError> {
        if !self.last_accepted_configuration().is_empty() {
            return reject(format!(
                "initial state already set: last-accepted configuration now {}",
                config_text(self.last_accepted_configuration())
            ));
        }
        self.persisted.set_last_accepted(initial)?;
        Ok(())
    }

    /// `handleStartJoin`: moves to `term`, persisted, and votes for
    /// `source`. The join may be sent only after this returns.
    ///
    /// # Errors
    ///
    /// A rejection when `term` is not above the current term; a failed
    /// write, after which the node has not voted.
    pub fn handle_start_join(
        &mut self,
        source: &DiscoveryNode,
        term: i64,
    ) -> Result<Join, CoordinationError> {
        if term <= self.current_term() {
            return reject(format!(
                "incoming term {term} not greater than current term {}",
                self.current_term()
            ));
        }
        self.persisted.set_current_term(term)?;
        self.last_published_version = 0;
        self.last_published_configuration = self.last_accepted_configuration().clone();
        self.started_join_since_last_reboot = true;
        self.election_won = false;
        self.join_votes = VoteCollection::new();
        self.publish_votes = VoteCollection::new();
        Ok(Join {
            source: self.local.clone(),
            target: source.clone(),
            term,
            last_accepted_term: self.last_accepted_term(),
            last_accepted_version: version_or_metadata_version(self.last_accepted()),
        })
    }

    /// `handleJoin`: counts a vote for this node. Whether the vote was new.
    ///
    /// # Errors
    ///
    /// A rejection for a join to another node, of another term, before
    /// this node moved its term since it started, from a fresher voter, or
    /// before any configuration was accepted.
    pub fn handle_join(&mut self, join: &Join) -> Result<bool, CoordinationError> {
        if !join.targets(&self.local) {
            return reject(format!(
                "handling join for the wrong node {}",
                self.local.id
            ));
        }
        if join.term != self.current_term() {
            return reject(format!(
                "incoming term {} does not match current term {}",
                join.term,
                self.current_term()
            ));
        }
        if !self.started_join_since_last_reboot {
            return reject(
                "ignored join as term has not been incremented yet after reboot".to_owned(),
            );
        }
        let accepted_term = self.last_accepted_term();
        if join.last_accepted_term > accepted_term {
            return reject(format!(
                "incoming last accepted term {} of join higher than current last accepted term {accepted_term}",
                join.last_accepted_term
            ));
        }
        let accepted_version = version_or_metadata_version(self.last_accepted());
        if join.last_accepted_term == accepted_term && join.last_accepted_version > accepted_version
        {
            return reject(format!(
                "incoming last accepted version {} of join higher than current last accepted version {accepted_version} in term {accepted_term}",
                join.last_accepted_version
            ));
        }
        if self.last_accepted_configuration().is_empty() {
            return reject(
                "rejecting join since this node has not received its initial configuration yet"
                    .to_owned(),
            );
        }
        let added = self.join_votes.add_join_vote(join);
        let was_won = self.election_won;
        // Once won, an election stays won: more votes only add to a quorum.
        self.election_won = was_won || self.is_election_quorum(&self.join_votes);
        if self.election_won && !was_won {
            self.last_published_version = self.last_accepted_version();
        }
        Ok(added)
    }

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

    /// `invariant`: the rules' own consistency, for tests.
    pub fn invariant_holds(&self) -> bool {
        let terms = self.last_accepted_term() <= self.current_term();
        let won = self.election_won == self.is_election_quorum(&self.join_votes);
        let published = if self.election_won {
            self.last_published_version >= self.last_accepted_version()
        } else {
            self.last_published_version == 0
        };
        let started = !self.election_won || self.started_join_since_last_reboot;
        let votes = self.publish_votes.is_empty() || self.election_won;
        terms && won && published && started && votes
    }
}

/// `VotingConfiguration.toString`.
fn config_text(configuration: &Set<String>) -> String {
    format!(
        "VotingConfiguration{{{}}}",
        configuration.as_slice().join(",")
    )
}
