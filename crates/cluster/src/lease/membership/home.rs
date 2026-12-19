//! Where a membership keeps its registers: the leases, the members index,
//! the digest and the verdict slots, in one register store.

use std::sync::Arc;

use oss_blob::state::StateStore;

use super::Membership;
use crate::error::ClusterError;

impl Membership {
    /// The same membership, its leases, members index, digest and verdict
    /// slots read and written in `state` instead of the object store it was
    /// built over. Call it before the first request: what this node knows of
    /// its own lease and the index generations is not carried across. Every
    /// node of a deployment, and every reader of a lease outside this type,
    /// must use the same store.
    #[must_use]
    pub fn with_state(mut self, state: Arc<dyn StateStore>) -> Self {
        self.store = state;
        self
    }

    /// The register store the leases are in, for a caller checking where a
    /// membership was built; lease writes go through this type only.
    #[must_use]
    pub fn state(&self) -> &Arc<dyn StateStore> {
        &self.store
    }

    /// The key of `node_id`'s lease in the register store.
    pub(in crate::lease) fn lease_key(&self, node_id: &str) -> Result<String, ClusterError> {
        Ok(oss_format::lease_key(&self.base, node_id)?)
    }
}
