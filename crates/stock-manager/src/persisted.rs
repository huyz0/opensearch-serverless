//! `CoordinationState.PersistedState`: the term and last accepted state a
//! cluster-manager-eligible node must not forget.
//!
//! Ported from `CoordinationState.PersistedState` and
//! `InMemoryPersistedState` at 3.10.0. A write returns only once it is
//! durable; the caller answers a peer only after that.

use std::fmt;

use oss_stock_cluster_state::ClusterState;

/// A persisted write failed: the node must not answer as if it succeeded.
///
/// After one, the persisted state is poisoned: what is durable may differ
/// from what it holds (a term written but not synced, or synced but not
/// acknowledged). The host stops this coordination state, makes no further
/// call on it, and builds a new one from what a fresh read of the store
/// finds, as a restart would.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistError {
    /// What failed, for the log and the refusal sent to the peer.
    pub message: String,
}

impl fmt::Display for PersistError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PersistError {}

/// The persisted term and last accepted state. A write returns only once
/// durable; after an error the instance is poisoned ([`PersistError`]).
pub trait PersistedState {
    /// `getCurrentTerm`.
    fn current_term(&self) -> i64;

    /// `getLastAcceptedState`.
    fn last_accepted(&self) -> &ClusterState;

    /// `setCurrentTerm`, durable on return.
    ///
    /// # Errors
    ///
    /// The write did not become durable.
    fn set_current_term(&mut self, term: i64) -> Result<(), PersistError>;

    /// `setLastAcceptedState`, durable on return.
    ///
    /// # Errors
    ///
    /// The write did not become durable.
    fn set_last_accepted(&mut self, state: ClusterState) -> Result<(), PersistError>;

    /// `markLastAcceptedStateAsCommitted`: the last accepted voting
    /// configuration becomes the committed one, and a known cluster UUID
    /// becomes committed; written only when either changed.
    ///
    /// # Errors
    ///
    /// The write did not become durable.
    fn mark_last_accepted_committed(&mut self) -> Result<(), PersistError> {
        match committed_form(self.last_accepted()) {
            Some(state) => self.set_last_accepted(state),
            None => Ok(()),
        }
    }
}

/// `UNKNOWN_CLUSTER_UUID`.
pub const UNKNOWN_CLUSTER_UUID: &str = "_na_";

/// The committed form of `state`, or `None` when committing changes
/// nothing (`commitVotingConfiguration` and the cluster UUID rule).
pub fn committed_form(state: &ClusterState) -> Option<ClusterState> {
    let coordination = &state.metadata.coordination;
    let config_moves = coordination.last_accepted != coordination.last_committed;
    let uuid_moves = state.metadata.cluster_uuid != UNKNOWN_CLUSTER_UUID
        && !state.metadata.cluster_uuid_committed;
    if !config_moves && !uuid_moves {
        return None;
    }
    // ALLOC: one copy of the last accepted state per commit that changes it.
    let mut committed = state.clone();
    if config_moves {
        committed.metadata.coordination.last_committed =
            committed.metadata.coordination.last_accepted.clone();
    }
    if uuid_moves {
        committed.metadata.cluster_uuid_committed = true;
    }
    Some(committed)
}

/// `InMemoryPersistedState`: for tests and simulations; never fails.
#[derive(Debug, Clone)]
pub struct InMemoryPersistedState {
    term: i64,
    accepted: ClusterState,
}

impl InMemoryPersistedState {
    /// A node at `term` that last accepted `accepted`.
    pub fn new(term: i64, accepted: ClusterState) -> Self {
        Self { term, accepted }
    }
}

impl PersistedState for InMemoryPersistedState {
    fn current_term(&self) -> i64 {
        self.term
    }

    fn last_accepted(&self) -> &ClusterState {
        &self.accepted
    }

    fn set_current_term(&mut self, term: i64) -> Result<(), PersistError> {
        self.term = term;
        Ok(())
    }

    fn set_last_accepted(&mut self, state: ClusterState) -> Result<(), PersistError> {
        self.accepted = state;
        Ok(())
    }
}
