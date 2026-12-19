//! Where a membership keeps its registers: the leases, the members index,
//! the digest and the verdict slots, in one register store.

use std::sync::Arc;

use oss_blob::state::StateStore;
use oss_format::{NodeLease, decode_members};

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

    /// Reads the lease at `key` through `buf`: its generation and lease.
    pub(in crate::lease) fn read_lease(
        &self,
        key: &str,
        buf: &mut [u8],
    ) -> Result<Option<(u64, NodeLease)>, ClusterError> {
        let Some(read) = self.store.read(key, buf)? else {
            return Ok(None);
        };
        let lease = NodeLease::parse(buf.get(..read.len).unwrap_or_default())?;
        Ok(Some((read.generation, lease)))
    }

    /// Reads the members index through `buf`: its generation and ids.
    pub(in crate::lease) fn read_index(
        &self,
        buf: &mut [u8],
    ) -> Result<Option<(u64, Vec<String>)>, ClusterError> {
        let Some(read) = self.store.read(&self.index_key, buf)? else {
            return Ok(None);
        };
        let ids = decode_members(buf.get(..read.len).unwrap_or_default())?;
        Ok(Some((read.generation, ids)))
    }
}
