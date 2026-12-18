//! Where a node keeps its deployment's registers, and every store over them,
//! built here and nowhere else in the node's shipping code: the catalog and
//! its change stripes, the cluster configuration, points in time, snapshot
//! captures and restores, shard heads, bucket manifests and commit
//! registers. `scripts/check-register-wiring.py` refuses their defaulting
//! constructors outside this file, so no store of a node reads or writes a
//! register in the object store while the rest keep it elsewhere.
//!
//! [`MetaRegisters::default`] keeps every register in the object store,
//! each store unchanged: no request is added or moved.

use std::fmt;
use std::sync::Arc;

use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobStore, PooledStore};
use oss_cluster::heads::{HeadRegisters, ShardHeadStore};
use oss_cluster::{ClusterError, LeaseClock, LivenessOracle};
use oss_mem::BufferPool;
use oss_meta::{
    ChangeStripes, ClusterConfig, DeleteMode, DescriptorStore, MetaError, PitClock,
    PointInTimeStore, SnapshotRestorer, SnapshotTaker,
};
use oss_writer::bucket::{BucketStore, ManifestWrite};
use oss_writer::pack::{CommitReferences, IndexHolds, PackError};
use oss_writer::publish::{OwnRegister, PublishError, ShardPublisher};
use oss_writer::takeover::HeadWriters;

/// The register store a node's metadata lives in: the object store's own
/// registers by default, or one store every node of the deployment shares.
#[derive(Clone, Default)]
pub struct MetaRegisters {
    held: Option<Arc<dyn StateStore>>,
}

impl fmt::Debug for MetaRegisters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.held.is_some() {
            "MetaRegisters(elsewhere)"
        } else {
            "MetaRegisters(object store)"
        })
    }
}

impl MetaRegisters {
    /// Every register in `state` instead of the object store. Every node of
    /// a deployment must use the same store.
    #[must_use]
    pub fn held_in(state: Arc<dyn StateStore>) -> Self {
        Self { held: Some(state) }
    }

    /// The registers `descriptors` was built with, for a part handed only
    /// the catalog.
    #[must_use]
    pub fn of(descriptors: &DescriptorStore) -> Self {
        Self {
            held: descriptors
                .registers_elsewhere()
                .then(|| Arc::clone(descriptors.registers())),
        }
    }

    /// The store the registers are in when it is not the object store.
    #[must_use]
    pub fn elsewhere(&self) -> Option<&Arc<dyn StateStore>> {
        self.held.as_ref()
    }

    /// The register store over `store`: the one held elsewhere, else the
    /// object store's own registers.
    #[must_use]
    pub fn state(&self, store: &Arc<dyn BlobStore>) -> Arc<dyn StateStore> {
        match &self.held {
            Some(held) => Arc::clone(held),
            // ALLOC: one adapter a caller, once at its construction.
            None => Arc::new(BlobState::new(Arc::clone(store))),
        }
    }

    /// The catalog under `base`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that cannot prefix a key.
    pub fn descriptors(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        deletes: DeleteMode,
    ) -> Result<DescriptorStore, MetaError> {
        let made = DescriptorStore::new(store, base, deletes)?;
        Ok(self.apply(made, DescriptorStore::with_state))
    }

    /// The change stripes under `base`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that cannot prefix a key.
    pub fn stripes(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
    ) -> Result<ChangeStripes, MetaError> {
        let made = ChangeStripes::new(store, base)?;
        Ok(self.apply(made, ChangeStripes::with_state))
    }

    /// The cluster configuration under `base`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that cannot prefix a key.
    pub fn cluster_config(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
    ) -> Result<ClusterConfig, MetaError> {
        let made = ClusterConfig::new(store, base)?;
        Ok(self.apply(made, ClusterConfig::with_state))
    }

    /// The points in time under `base`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that cannot prefix a key.
    pub fn pits(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        clock: PitClock,
    ) -> Result<PointInTimeStore, MetaError> {
        let made = PointInTimeStore::new(store, base, clock)?;
        Ok(self.apply(made, PointInTimeStore::with_state))
    }

    /// The snapshot taker under `base`.
    #[must_use]
    pub fn snapshot_taker(&self, store: Arc<dyn BlobStore>, base: &str) -> SnapshotTaker {
        self.apply(SnapshotTaker::new(store, base), SnapshotTaker::with_state)
    }

    /// The snapshot restorer under `base`.
    #[must_use]
    pub fn snapshot_restorer(&self, store: Arc<dyn BlobStore>, base: &str) -> SnapshotRestorer {
        self.apply(
            SnapshotRestorer::new(store, base),
            SnapshotRestorer::with_state,
        )
    }

    /// The shard heads under `base`.
    ///
    /// # Errors
    ///
    /// [`ClusterError`] for a base that cannot prefix a key.
    pub fn heads(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        (clock, lease_ttl_millis): (Arc<dyn LeaseClock>, i64),
        oracle: Arc<LivenessOracle>,
    ) -> Result<ShardHeadStore, ClusterError> {
        let made = ShardHeadStore::new(store, base, clock, lease_ttl_millis, oracle)?;
        Ok(self.apply(made, ShardHeadStore::with_state))
    }

    /// The shard heads under `base`, read and removed as plain registers.
    ///
    /// # Errors
    ///
    /// [`ClusterError`] for a base that cannot prefix a key.
    pub fn head_registers(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
    ) -> Result<HeadRegisters, ClusterError> {
        let made = HeadRegisters::new(store, base)?;
        Ok(self.apply(made, HeadRegisters::with_state))
    }

    /// The writers' view of the shard heads under `base`.
    #[must_use]
    pub fn head_writers(&self, store: Arc<dyn BlobStore>, base: &str) -> HeadWriters {
        self.apply(HeadWriters::new(store, base), HeadWriters::with_state)
    }

    /// The bucket manifests under `base`.
    #[must_use]
    pub fn buckets(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        write: ManifestWrite,
    ) -> BucketStore {
        self.apply(
            BucketStore::new(store, base, write),
            BucketStore::with_state,
        )
    }

    /// The pack collector's reader of commit registers under `base`.
    ///
    /// # Errors
    ///
    /// [`PackError`] for a base that cannot prefix a key.
    pub fn commit_references(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        holds: Arc<dyn IndexHolds>,
    ) -> Result<CommitReferences, PackError> {
        let made = CommitReferences::new(store, base, holds)?;
        Ok(self.apply(made, CommitReferences::with_state))
    }

    /// The publisher of `shard` under `base`, its commit register in this
    /// register store.
    ///
    /// # Errors
    ///
    /// [`PublishError`] when the shard or base cannot be part of a key.
    pub fn publisher(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        shard: &oss_format::ShardRef<'_>,
    ) -> Result<ShardPublisher, PublishError> {
        let mut made = ShardPublisher::new(store, base, shard)?;
        if let Some(held) = &self.held {
            // ALLOC: one register a publisher.
            let register = OwnRegister::in_state(Arc::clone(held), shard.manifest_key(base)?);
            made.commit_register(Arc::new(register));
        }
        Ok(made)
    }

    /// A pooled reader store over `store`, reading registers here.
    #[must_use]
    pub fn pooled<S: BlobStore>(&self, store: S, buffers: BufferPool) -> PooledStore<S> {
        let made = PooledStore::new(store, buffers);
        self.apply(made, PooledStore::with_registers)
    }

    /// `made`, moved onto the register store held elsewhere if there is one.
    fn apply<T>(&self, made: T, with: impl FnOnce(T, Arc<dyn StateStore>) -> T) -> T {
        match &self.held {
            Some(held) => with(made, Arc::clone(held)),
            None => made,
        }
    }
}

#[cfg(test)]
#[path = "meta_registers_tests.rs"]
mod tests;
