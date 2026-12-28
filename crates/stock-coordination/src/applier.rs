//! What the follower asks of the cluster-state model: read a published
//! state or diff, keep it pending until the follower accepts or refuses
//! it, and validate a state sent before a join.
//!
//! The follower never decodes a cluster state itself; it needs only the
//! few fields in [`StateSummary`]. The model behind the trait (the
//! `oss-cluster-state` crate, in the node) decodes the rest.
//!
//! A cluster-manager-eligible node is a voter: its term and last accepted
//! state must survive a restart, or it could vote twice in one term. The
//! `store_` methods make them durable; the follower calls each after its
//! rules pass and before it answers, and answers nothing more once one
//! fails. A node that never votes keeps their defaults, which store
//! nothing.

use oss_transport::node::DiscoveryNode;

use crate::wire::{Publication, Rejection};

/// The fields of a cluster state the follower's rules read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateSummary {
    /// `coordinationMetadata().term()`.
    pub term: i64,
    /// `version()`.
    pub version: i64,
    /// `stateUUID()`.
    pub state_uuid: String,
    /// `metadata().clusterUUID()`.
    pub cluster_uuid: String,
    /// `metadata().clusterUUIDCommitted()`.
    pub cluster_uuid_committed: bool,
    /// `nodes().getClusterManagerNode()`: the publishing manager.
    pub cluster_manager: Option<DiscoveryNode>,
    /// `nodes().getClusterManagerNodes()`: where discovery probes first
    /// after losing the manager.
    pub cluster_manager_nodes: Vec<DiscoveryNode>,
}

/// The cluster-state model the follower hands published bytes to.
pub trait Applier {
    /// Reads a publication: a whole state, or a diff applied to the last
    /// state seen (the last accepted, or the last committed). The result
    /// is held pending until [`Applier::accept`] or [`Applier::discard`].
    ///
    /// # Errors
    ///
    /// A [`Rejection`] the follower answers with: an incompatible-version
    /// one for a diff with no state, or the wrong state, to apply it to
    /// (the manager then sends the whole state), an illegal-argument one
    /// for bytes the model cannot read (a custom it does not know).
    fn read(&mut self, publication: &Publication) -> Result<StateSummary, Rejection>;

    /// Runs the join validators of [`Applier::validate`] on the pending
    /// state: the follower asks when a publication's term is above the
    /// last accepted state's, the first from a new manager
    /// (`Coordinator.handlePublishRequest`).
    ///
    /// # Errors
    ///
    /// The validator's [`Rejection`].
    fn validate_pending(&mut self) -> Result<(), Rejection>;

    /// The pending state becomes the last accepted and the last seen.
    fn accept(&mut self);

    /// The pending state is dropped; the last seen is unchanged.
    fn discard(&mut self);

    /// The last accepted state, at `term` and `version`, is committed:
    /// keep it for the host to apply ([`crate::Effect::Apply`]), whatever
    /// is accepted after it.
    fn commit(&mut self, term: i64, version: i64);

    /// Reads a whole state sent to validate a join
    /// (`ValidateJoinRequest`): the node must be able to read every part
    /// of it, and the state must pass the join validators
    /// (`JoinTaskExecutor`'s node and index version checks, and any the
    /// node adds). The follower checks the cluster UUID itself. Nothing
    /// is kept.
    ///
    /// # Errors
    ///
    /// As [`Applier::read`].
    fn validate(&mut self, state: &[u8]) -> Result<StateSummary, Rejection>;

    /// `PersistedState.setCurrentTerm`: `term` is the current term, durable
    /// on return.
    ///
    /// # Errors
    ///
    /// The write did not become durable; the follower answers nothing more.
    fn store_term(&mut self, term: i64) -> Result<(), Rejection> {
        let _ = term;
        Ok(())
    }

    /// `PersistedState.setLastAcceptedState`: the pending state is the last
    /// accepted, durable on return. [`Applier::accept`] follows.
    ///
    /// # Errors
    ///
    /// As [`Applier::store_term`].
    fn store_pending(&mut self) -> Result<(), Rejection> {
        Ok(())
    }

    /// `PersistedState.markLastAcceptedStateAsCommitted`: the last accepted
    /// state, at `term` and `version`, is committed, durable on return.
    /// [`Applier::commit`] follows.
    ///
    /// # Errors
    ///
    /// As [`Applier::store_term`].
    fn store_commit(&mut self, term: i64, version: i64) -> Result<(), Rejection> {
        let _ = (term, version);
        Ok(())
    }
}
