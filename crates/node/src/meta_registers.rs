//! Where a node keeps its deployment's registers, and every store over them,
//! built here and nowhere else in the node's shipping code: the catalog and
//! its change stripes, the cluster configuration, the node leases, points
//! in time, snapshot captures and restores, shard heads, bucket manifests
//! and commit registers. `scripts/check-register-wiring.py` refuses their defaulting
//! constructors outside this file, so no store of a node reads or writes a
//! register in the object store while the rest keep it elsewhere.
//!
//! [`MetaRegisters::default`] keeps every register in the object store,
//! each store unchanged: no request is added or moved.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::state::{BlobState, StateStore};
use oss_blob::{BlobStore, PooledStore};
use oss_cluster::heads::{HeadRegisters, ShardHeadStore};
use oss_cluster::{ClusterError, LeaseClock, LeaseConfig, LivenessOracle, Membership};
use oss_mem::BufferPool;
use oss_meta::{
    ChangeStripes, ClusterConfig, DeleteMode, DescriptorStore, MetaError, PitClock,
    PointInTimeStore, SnapshotRestorer, SnapshotTaker,
};
use oss_writer::bucket::{BucketStore, ManifestWrite};
use oss_writer::pack::{CommitReferences, IndexHolds, PackError};
use oss_writer::publish::{OwnRegister, PublishError, ShardPublisher};
use oss_writer::takeover::HeadWriters;

use crate::index_cache::{IndexCache, StripeWatch};

/// The register stores a node's metadata lives in, one home a family: the
/// object store's own registers by default, or one store every node of the
/// deployment shares. The catalog (names, descriptors, change stripes), the
/// cluster configuration, the node leases (with the members index, digest
/// and verdict slots) and the shards' registers (heads, commit registers,
/// bucket manifests, and the points in time and snapshots that read them)
/// each have a home, so the catalog can move while the shards' registers
/// stay where they publish.
#[derive(Clone, Default)]
pub struct MetaRegisters {
    catalog: Option<Arc<dyn StateStore>>,
    config: Option<Arc<dyn StateStore>>,
    members: Option<Arc<dyn StateStore>>,
    shards: Option<Arc<dyn StateStore>>,
    /// Asked by every catalog these registers make before it creates a name.
    creates: Option<Arc<dyn oss_meta::CreateCheck>>,
    /// Asked by every catalog these registers make before every create,
    /// whichever check the create asks.
    places: Option<Arc<dyn oss_meta::CreateCheck>>,
    changes: Option<Arc<dyn oss_meta::CreateCheck>>,
}

impl fmt::Debug for MetaRegisters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let home = |held: &Option<Arc<dyn StateStore>>| {
            if held.is_some() {
                "elsewhere"
            } else {
                "object store"
            }
        };
        f.debug_struct("MetaRegisters")
            .field("catalog", &home(&self.catalog))
            .field("config", &home(&self.config))
            .field("members", &home(&self.members))
            .field("shards", &home(&self.shards))
            .finish()
    }
}

impl MetaRegisters {
    /// Every register in `state` instead of the object store. Every node of
    /// a deployment must use the same store.
    #[must_use]
    pub fn held_in(state: Arc<dyn StateStore>) -> Self {
        Self {
            catalog: Some(Arc::clone(&state)),
            config: Some(Arc::clone(&state)),
            members: Some(Arc::clone(&state)),
            shards: Some(state),
            creates: None,
            places: None,
            changes: None,
        }
    }

    /// The catalog's registers in `state`; the cluster configuration, the
    /// leases and the shards' registers stay in the object store. Every node of a
    /// deployment must use the same.
    #[must_use]
    pub fn catalog_in(state: Arc<dyn StateStore>) -> Self {
        Self {
            catalog: Some(state),
            ..Self::default()
        }
    }

    /// The same homes, the node leases (with the members index, digest and
    /// verdict slots) in `state`. Every node of a deployment must use the
    /// same.
    #[must_use]
    pub fn with_members(self, state: Arc<dyn StateStore>) -> Self {
        Self {
            members: Some(state),
            ..self
        }
    }

    /// The same homes, the shards' registers (heads, head writers, commit
    /// registers, bucket manifests, points in time) in `state`. Every node
    /// of a deployment must use the same.
    #[must_use]
    pub fn with_shards(self, state: Arc<dyn StateStore>) -> Self {
        Self {
            shards: Some(state),
            ..self
        }
    }

    /// The store the catalog's registers are in when it is not the object
    /// store.
    #[must_use]
    pub fn catalog_elsewhere(&self) -> Option<&Arc<dyn StateStore>> {
        self.catalog.as_ref()
    }

    /// The register store the node leases are in over `store`: the one held
    /// elsewhere, else the object store's own registers. Every reader of a
    /// lease takes it from here, so a successor reads a dead node's
    /// write-log epochs where that node wrote them.
    #[must_use]
    pub fn lease_state(&self, store: &Arc<dyn BlobStore>) -> Arc<dyn StateStore> {
        held_or_bucket(&self.members, store)
    }

    /// The membership over the leases under `base`, kept in their home.
    ///
    /// # Errors
    ///
    /// [`ClusterError`] for a base that cannot prefix a key or a lifetime
    /// that is not positive.
    pub fn membership(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        clock: Arc<dyn LeaseClock>,
        config: LeaseConfig,
    ) -> Result<Membership, ClusterError> {
        let made = Membership::new(store, base, clock, config)?;
        Ok(apply(made, &self.members, Membership::with_state))
    }

    /// The store the shards' registers are in when it is not the object
    /// store.
    #[must_use]
    pub fn shards_elsewhere(&self) -> Option<&Arc<dyn StateStore>> {
        self.shards.as_ref()
    }

    /// The shards' register store over `store`: the one held elsewhere,
    /// else the object store's own registers.
    #[must_use]
    pub fn shard_state(&self, store: &Arc<dyn BlobStore>) -> Arc<dyn StateStore> {
        held_or_bucket(&self.shards, store)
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
        let made = apply(made, &self.catalog, DescriptorStore::with_state);
        let made = match &self.creates {
            Some(check) => made.check_creates_with(Arc::clone(check)),
            None => made,
        };
        let made = match &self.places {
            Some(check) => made.place_creates_with(Arc::clone(check)),
            None => made,
        };
        let made = match &self.changes {
            Some(check) => made.check_changes_with(Arc::clone(check)),
            None => made,
        };
        // The shards' registers it names live in their own home.
        Ok(match &self.shards {
            Some(held) => made.with_shard_registers(Arc::clone(held)),
            None => made.with_shard_registers_in_the_object_store(),
        })
    }

    /// These registers, with every catalog they make asking `check` before
    /// it creates an index or alias, in place of any check given before.
    #[must_use]
    pub fn checking_creates(mut self, check: Arc<dyn oss_meta::CreateCheck>) -> Self {
        self.creates = Some(check);
        self
    }

    /// These registers, with every catalog they make refusing, before any
    /// create, a name whose slot this cluster may not create in
    /// (`serverless.clusters.*`), and a name the stock cluster holds while
    /// `live` names one (a route node, ADR 0218 section 9). A node without
    /// every role asks no stock cluster.
    #[must_use]
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub(crate) fn routing_creates(mut self, live: &crate::plugin_gates::PluginGates) -> Self {
        // ALLOC: once a node, at assembly.
        self.places = Some(Arc::new(crate::settings::clusters_live::SlotCheck::new(
            Arc::clone(&live.clusters),
        )));
        // ALLOC: once a node, at assembly.
        self.changes = Some(Arc::new(crate::settings::clusters_fence::FrozenCheck::new(
            Arc::clone(&live.clusters),
        )));
        let this = self;
        #[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
        return this.checking_creates(Arc::new(
            crate::plugin_proxy::divert::creates::NotHeldThere::new(Arc::clone(
                &live.stock_upstream,
            )),
        ));
        #[cfg(not(all(feature = "reader", feature = "writer", feature = "coordinator")))]
        this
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
        Ok(apply(made, &self.catalog, ChangeStripes::with_state))
    }

    /// The index cache over the change stripes under `base`, trusting a
    /// confirmation for `window` and judging time by `now`. A catalog held
    /// elsewhere is also watched through its store's change feed, so a
    /// stripe read once stays confirmed until the feed names a change; the
    /// object store has no feed, and its cache reads stripes as before.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that cannot prefix a key.
    pub fn index_cache(
        &self,
        (store, base): (Arc<dyn BlobStore>, &str),
        window: Duration,
        now: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Result<IndexCache, MetaError> {
        let cache = IndexCache::new(self.stripes(store, base)?, window, now);
        Ok(match &self.catalog {
            Some(held) => cache.with_watch(StripeWatch::new(Arc::clone(held), base, window)),
            None => cache,
        })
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
        Ok(apply(made, &self.config, ClusterConfig::with_state))
    }

    /// The cluster config register of a stock cluster's members under
    /// `base`, read by a release from that cluster: the object store's own,
    /// where stock members keep their registers, whatever this node's home.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that cannot prefix a key.
    pub fn stock_cluster_config(
        store: Arc<dyn BlobStore>,
        base: &str,
    ) -> Result<ClusterConfig, MetaError> {
        ClusterConfig::new(store, base)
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
        Ok(apply(made, &self.shards, PointInTimeStore::with_state))
    }

    /// The snapshot taker under `base`.
    #[must_use]
    pub fn snapshot_taker(&self, store: Arc<dyn BlobStore>, base: &str) -> SnapshotTaker {
        apply(
            SnapshotTaker::new(store, base),
            &self.shards,
            SnapshotTaker::with_state,
        )
    }

    /// The snapshot restorer under `base`.
    #[must_use]
    pub fn snapshot_restorer(&self, store: Arc<dyn BlobStore>, base: &str) -> SnapshotRestorer {
        apply(
            SnapshotRestorer::new(store, base),
            &self.shards,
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
        Ok(apply(made, &self.shards, ShardHeadStore::with_state))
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
        Ok(apply(made, &self.shards, HeadRegisters::with_state))
    }

    /// The writers' view of the shard heads under `base`.
    #[must_use]
    pub fn head_writers(&self, store: Arc<dyn BlobStore>, base: &str) -> HeadWriters {
        apply(
            HeadWriters::new(store, base),
            &self.shards,
            HeadWriters::with_state,
        )
    }

    /// The bucket manifests under `base`.
    #[must_use]
    pub fn buckets(
        &self,
        store: Arc<dyn BlobStore>,
        base: &str,
        write: ManifestWrite,
    ) -> BucketStore {
        apply(
            BucketStore::new(store, base, write),
            &self.shards,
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
        let made = apply(made, &self.catalog, CommitReferences::with_catalog_state);
        Ok(apply(
            made,
            &self.shards,
            CommitReferences::with_shard_state,
        ))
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
        if let Some(held) = &self.shards {
            // ALLOC: one register a publisher.
            let register = OwnRegister::in_state(Arc::clone(held), shard.manifest_key(base)?);
            made.commit_register(Arc::new(register));
        }
        Ok(made)
    }

    /// A pooled reader store over `store`, reading each family's registers
    /// in its home.
    #[must_use]
    pub fn pooled<S: BlobStore>(&self, store: S, buffers: BufferPool) -> PooledStore<S> {
        let made = PooledStore::new(store, buffers);
        let made = apply(made, &self.catalog, PooledStore::with_catalog_registers);
        apply(made, &self.shards, PooledStore::with_shard_registers)
    }
}

/// The register store `held` names, else `store`'s own registers.
fn held_or_bucket(
    held: &Option<Arc<dyn StateStore>>,
    store: &Arc<dyn BlobStore>,
) -> Arc<dyn StateStore> {
    match held {
        Some(held) => Arc::clone(held),
        // ALLOC: one adapter a caller, once at its construction.
        None => Arc::new(BlobState::new(Arc::clone(store))),
    }
}

/// `made`, moved onto `held` if its family is kept elsewhere.
fn apply<T>(
    made: T,
    held: &Option<Arc<dyn StateStore>>,
    with: impl FnOnce(T, Arc<dyn StateStore>) -> T,
) -> T {
    match held {
        Some(held) => with(made, Arc::clone(held)),
        None => made,
    }
}

#[cfg(test)]
#[path = "meta_registers_tests.rs"]
mod tests;
