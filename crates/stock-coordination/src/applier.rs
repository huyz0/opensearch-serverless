//! What the follower asks of the cluster-state model: read a published
//! state or diff, keep it pending until the follower accepts or refuses
//! it, and validate a state sent before a join.
//!
//! The follower never decodes a cluster state itself; it needs only the
//! few fields in [`StateSummary`]. The model behind the trait (the
//! `oss-cluster-state` crate, in the node) decodes the rest.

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

    /// The pending state becomes the last accepted and the last seen.
    fn accept(&mut self);

    /// The pending state is dropped; the last seen is unchanged.
    fn discard(&mut self);

    /// Reads a whole state sent to validate a join
    /// (`ValidateJoinRequest`): the node must be able to read every part
    /// of it. Nothing is kept.
    ///
    /// # Errors
    ///
    /// As [`Applier::read`].
    fn validate(&mut self, state: &[u8]) -> Result<StateSummary, Rejection>;
}
