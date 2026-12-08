//! What the repair reaches, and those seams over the node's membership and
//! the state store.

use std::sync::Arc;

use oss_blob::{BlobStore, StateStore};
use oss_cluster::holdings::pending::{Added, PendingRepairs};
use oss_cluster::holdings::{Cleared, Holdings};
use oss_cluster::lease::{DeadLease, Membership};
use oss_format::{MAX_LEASE_BYTES, NodeLease, PendingRepair, lease_key};

/// The leases the repair reads.
pub trait Fleet: Send + Sync {
    /// The live members as last refreshed, this node among them. No request.
    fn live(&self) -> Arc<[NodeLease]>;
    /// The dead leases the last refresh read. No request.
    fn dead(&self) -> Vec<DeadLease>;
    /// One read of `node`'s lease; `None` when it has none.
    ///
    /// # Errors
    ///
    /// The store's error, or a lease that does not parse.
    fn lease(&self, node: &str) -> Result<Option<NodeLease>, String>;
}

/// The holdings records and the pending repairs register.
pub trait Records: Send + Sync {
    /// The process owning `node`'s record: one read.
    ///
    /// # Errors
    ///
    /// The store's error, or a corrupt owner register.
    fn owner(&self, node: &str) -> Result<Option<String>, String>;
    /// The register's entries: one read.
    ///
    /// # Errors
    ///
    /// The store's error, or a corrupt register.
    fn pending(&self) -> Result<Vec<PendingRepair>, String>;
    /// Adds `entry` by conditional swap.
    ///
    /// # Errors
    ///
    /// As [`Records::pending`], and a swap that keeps failing.
    fn add(&self, entry: &PendingRepair) -> Result<Added, String>;
    /// Removes the entry for `node` and `ephemeral`, if there.
    ///
    /// # Errors
    ///
    /// As [`Records::add`].
    fn remove(&self, node: &str, ephemeral: &str) -> Result<(), String>;
    /// Clears `node`'s record after process `dead` was lost: every shard
    /// counts as repaired, since in hybrid mode the object store holds them.
    ///
    /// # Errors
    ///
    /// The store's error, or a corrupt record.
    fn clear(&self, node: &str, dead: &str) -> Result<Cleared, String>;
}

/// [`Fleet`] over the node's membership and one store read a lease.
pub struct MembershipFleet {
    membership: Arc<Membership>,
    store: Arc<dyn BlobStore>,
    base: String,
}

impl MembershipFleet {
    /// The fleet `membership` sees, leases read from `store` under `base`.
    #[must_use]
    pub fn new(membership: Arc<Membership>, store: Arc<dyn BlobStore>, base: &str) -> Self {
        Self {
            membership,
            store,
            base: base.to_owned(),
        }
    }
}

impl Fleet for MembershipFleet {
    fn live(&self) -> Arc<[NodeLease]> {
        self.membership.current()
    }

    fn dead(&self) -> Vec<DeadLease> {
        self.membership.dead_leases()
    }

    fn lease(&self, node: &str) -> Result<Option<NodeLease>, String> {
        let key = lease_key(&self.base, node).map_err(|e| e.to_string())?;
        // ALLOC: one lease's bytes, at most MAX_LEASE_BYTES, a read.
        let mut buf = vec![0u8; MAX_LEASE_BYTES];
        let Some(read) = self
            .store
            .read_register(&key, &mut buf)
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        NodeLease::parse(buf.get(..read.len).unwrap_or_default())
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

/// [`Records`] over the state store under `base`.
pub struct StoreRecords {
    state: Arc<dyn StateStore>,
    base: String,
}

impl StoreRecords {
    /// The records in `state` under `base`.
    #[must_use]
    pub fn new(state: Arc<dyn StateStore>, base: &str) -> Self {
        Self {
            state,
            base: base.to_owned(),
        }
    }

    fn register(&self) -> Result<PendingRepairs<'_>, String> {
        PendingRepairs::new(&*self.state, &self.base).map_err(|e| e.to_string())
    }
}

impl Records for StoreRecords {
    fn owner(&self, node: &str) -> Result<Option<String>, String> {
        Holdings::owner(&*self.state, &self.base, node).map_err(|e| e.to_string())
    }

    fn pending(&self) -> Result<Vec<PendingRepair>, String> {
        self.register()?
            .read()
            .map(|(_, entries)| entries)
            .map_err(|e| e.to_string())
    }

    fn add(&self, entry: &PendingRepair) -> Result<Added, String> {
        self.register()?.add(entry).map_err(|e| e.to_string())
    }

    fn remove(&self, node: &str, ephemeral: &str) -> Result<(), String> {
        self.register()?
            .remove(node, ephemeral)
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn clear(&self, node: &str, dead: &str) -> Result<Cleared, String> {
        Holdings::clear(&*self.state, &self.base, node, dead, &|_| true).map_err(|e| e.to_string())
    }
}
