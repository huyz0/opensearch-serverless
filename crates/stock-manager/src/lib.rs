//! The cluster-manager side of stock OpenSearch's Zen2 coordination,
//! ported from 3.10.0's `org.opensearch.cluster.coordination` for a node
//! with the `cluster_manager` role.
//!
//! Sans-IO. [`CoordinationState`] holds the voting rules of a
//! cluster-manager-eligible node: its persisted term and last accepted
//! state ([`PersistedState`]), the join votes of an election, the value it
//! publishes and the publish votes that commit it. [`prevote`] holds
//! pre-voting: the messages, the answer an eligible node gives, and a
//! candidate's round.
//!
//! Not built yet: the election scheduler, the candidate and leader state
//! machine, publication to followers, the followers checker, the lag
//! detector, the reconfigurator, cluster bootstrap and a durable
//! persisted state.

pub mod abdication;
pub mod caretaker;
pub mod disk;
pub mod elected;
pub mod election;
pub mod gateway;
pub mod persisted;
pub mod prevote;
pub mod state;
pub mod strategy;
pub mod voting;

pub use disk::{DiskPersistedState, Files, MemFiles};
pub use persisted::{InMemoryPersistedState, PersistError, PersistedState};
pub use prevote::{PreVoteAnswerer, PreVoteRequest, PreVoteResponse, PreVotingRound, RoundStep};
pub use state::{CoordinationError, CoordinationState};
pub use strategy::{DefaultElectionStrategy, ElectionStrategy, LocalTerms, is_election_quorum};
pub use voting::{VoteCollection, has_quorum};
