//! What the repair reaches, and those seams over the node's membership and
//! the state store.

use std::sync::Arc;

use oss_blob::StateStore;
use oss_cluster::holdings::pending::{Added, PendingRepairs};
use oss_cluster::holdings::{Cleared, Holdings};
use oss_cluster::lease::{DeadLease, Membership};
use oss_format::{MAX_LEASE_BYTES, NodeLease, PendingRepair, lease_key};

use super::walk::WalkRecords;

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

/// [`Fleet`] over the node's membership and one read a lease, in the
/// register store the membership keeps its leases in.
pub struct MembershipFleet {
    membership: Arc<Membership>,
    base: String,
}

impl MembershipFleet {
    /// The fleet `membership` sees, leases read where it keeps them under
    /// `base`.
    #[must_use]
    pub fn new(membership: Arc<Membership>, base: &str) -> Self {
        Self {
            membership,
            // ALLOC: the base, once a repair.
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
            .membership
            .state()
            .read(&key, &mut buf)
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

impl WalkRecords for StoreRecords {
    fn lines(
        &self,
        node: &str,
        chunks: Option<&[usize]>,
    ) -> Result<Vec<(String, Option<String>)>, String> {
        // ALLOC: one entry a line of the record, at most its chunks' lines.
        let mut lines = Vec::new();
        let mut visit = |key: &str, index: Option<&str>| {
            // ALLOC: as above.
            lines.push((key.to_owned(), index.map(str::to_owned)));
        };
        match chunks {
            None => Holdings::read_lines(&*self.state, &self.base, node, &mut visit),
            Some(chunks) => Holdings::read_lines_of(
                &*self.state,
                &self.base,
                node,
                chunks.iter().copied(),
                &mut visit,
            ),
        }
        .map_err(|e| e.to_string())?;
        Ok(lines)
    }

    fn clear_some(
        &self,
        node: &str,
        dead: &str,
        repaired: &dyn Fn(&str) -> bool,
        chunks: Option<&[usize]>,
    ) -> Result<(Cleared, Vec<usize>), String> {
        // ALLOC: one number a chunk kept, at most HOLDINGS_CHUNKS.
        let mut kept = Vec::new();
        let cleared = Holdings::clear_chunks(
            &*self.state,
            &self.base,
            node,
            dead,
            (repaired, chunks),
            &mut kept,
        )
        .map_err(|e| e.to_string())?;
        Ok((cleared, kept))
    }
}
