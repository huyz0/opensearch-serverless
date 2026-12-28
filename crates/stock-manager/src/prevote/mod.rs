//! Pre-voting: an eligible node's answer and a candidate's round.
//!
//! Ported from `PreVoteCollector` at 3.10.0. The answerer holds what the
//! Java keeps in its `state` tuple (the known leader and the response to
//! give); a round collects the answers of one candidacy and says when to
//! start the election. Every term seen in a request or an answer is the
//! host's to feed to its `updateMaxTermSeen`. The node health refusal is
//! the host's too: it answers before asking the answerer.

pub use oss_stock_coordination::wire::{PreVoteRequest, PreVoteResponse, node_text};

use oss_stock_cluster_state::{ClusterState, Set};
use oss_stock_coordination::wire::{Join, Rejection};

use oss_transport::node::DiscoveryNode;

use crate::state::{term_of, version_or_metadata_version};
use crate::strategy::{ElectionStrategy, LocalTerms, is_election_quorum};
use crate::voting::VoteCollection;

/// The answering side of `PreVoteCollector`. It exists only once the
/// node knows its response (the Java asserts it is set before a request).
#[derive(Debug, Clone)]
pub struct PreVoteAnswerer {
    leader: Option<DiscoveryNode>,
    response: PreVoteResponse,
}

impl PreVoteAnswerer {
    /// An answerer giving `response`, following `leader` if any.
    pub fn new(response: PreVoteResponse, leader: Option<DiscoveryNode>) -> Self {
        Self { leader, response }
    }

    /// `update`: the response to give and the known leader, if any.
    pub fn update(&mut self, response: PreVoteResponse, leader: Option<DiscoveryNode>) {
        self.response = response;
        self.leader = leader;
    }

    /// The response this node gives.
    pub fn response(&self) -> PreVoteResponse {
        self.response
    }

    /// `handlePreVoteRequest`: answers while no leader is known, or when
    /// the asker is the leader itself.
    ///
    /// # Errors
    ///
    /// A coordination rejection while another node leads.
    pub fn answer(&self, request: &PreVoteRequest) -> Result<PreVoteResponse, Rejection> {
        match &self.leader {
            Some(leader) if leader.ephemeral_id != request.source.ephemeral_id => {
                Err(Rejection::coordination(format!(
                    "rejecting PreVoteRequest{{sourceNode={}, currentTerm={}}} as there is already a leader",
                    node_text(&request.source),
                    request.current_term
                )))
            }
            _ => Ok(self.response),
        }
    }
}

/// What a round did with one answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundStep {
    /// The round is closed; the answer is dropped.
    Closed,
    /// The answerer is fresher than this candidate; the answer is dropped.
    Fresher,
    /// Counted; no election quorum yet.
    NoQuorum,
    /// Counted; the election was already started by an earlier answer.
    AlreadyStarted,
    /// Counted, and the answers are an election quorum: start the election
    /// now, once.
    StartElection,
}

/// `PreVotingRound`: one candidacy's pre-votes.
#[derive(Debug, Clone)]
pub struct PreVotingRound {
    local: DiscoveryNode,
    accepted_term: i64,
    accepted_version: i64,
    last_committed: Set<String>,
    last_accepted: Set<String>,
    current_term: i64,
    received: Vec<(DiscoveryNode, PreVoteResponse)>,
    election_started: bool,
    closed: bool,
}

impl PreVotingRound {
    /// A round for `local` over its last accepted `state`, started at
    /// `current_term`. The request to broadcast is [`Self::request`].
    pub fn new(local: DiscoveryNode, state: &ClusterState, current_term: i64) -> Self {
        Self {
            local,
            accepted_term: term_of(state),
            accepted_version: version_or_metadata_version(state),
            last_committed: state.metadata.coordination.last_committed.clone(),
            last_accepted: state.metadata.coordination.last_accepted.clone(),
            current_term,
            received: Vec::new(),
            election_started: false,
            closed: false,
        }
    }

    /// The request sent to every eligible peer.
    pub fn request(&self) -> PreVoteRequest {
        PreVoteRequest {
            parent: oss_transport::stream::TaskId::EMPTY,
            source: self.local.clone(),
            current_term: self.current_term,
        }
    }

    /// `handlePreVoteResponse`: counts `sender`'s answer unless the round
    /// is closed or the sender is fresher, and says whether to start the
    /// election. `own` is the response this node gives now, read afresh
    /// for every answer as the Java does.
    pub fn handle(
        &mut self,
        sender: &DiscoveryNode,
        response: PreVoteResponse,
        own: PreVoteResponse,
        strategy: &impl ElectionStrategy,
    ) -> RoundStep {
        if self.closed {
            return RoundStep::Closed;
        }
        if response.last_accepted_term > self.accepted_term
            || (response.last_accepted_term == self.accepted_term
                && response.last_accepted_version > self.accepted_version)
        {
            return RoundStep::Fresher;
        }
        match self
            .received
            .iter_mut()
            .find(|(node, _)| node.ephemeral_id == sender.ephemeral_id)
        {
            Some(entry) => entry.1 = response,
            // ALLOC: one entry per eligible peer that answers, a handful.
            None => self.received.push((sender.clone(), response)),
        }
        // ALLOC: a vote and a join per answer so far, a handful.
        let mut votes = VoteCollection::new();
        for (node, answer) in &self.received {
            votes.add_join_vote(&Join {
                source: node.clone(),
                target: self.local.clone(),
                term: answer.current_term,
                last_accepted_term: answer.last_accepted_term,
                last_accepted_version: answer.last_accepted_version,
            });
        }
        let terms = LocalTerms {
            current_term: own.current_term,
            accepted_term: own.last_accepted_term,
            accepted_version: own.last_accepted_version,
        };
        if !is_election_quorum(
            strategy,
            &self.local,
            terms,
            &self.last_committed,
            &self.last_accepted,
            &votes,
        ) {
            return RoundStep::NoQuorum;
        }
        if self.election_started {
            return RoundStep::AlreadyStarted;
        }
        self.election_started = true;
        RoundStep::StartElection
    }

    /// `close`: later answers are dropped.
    pub fn close(&mut self) {
        self.closed = true;
    }
}
