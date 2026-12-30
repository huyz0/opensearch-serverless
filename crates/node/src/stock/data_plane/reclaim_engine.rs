//! The engine that runs a member's [`Reclaim`] beside the one it wraps:
//! each state's deletes are noted after the wrapped engine forgets what it
//! owed for them, and a due drain is started as the data plane wakes.
//! Everything else is the wrapped engine's.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{CloseAsk, SearchAsk, Searched};
use super::engine::{Engine, Prepared};
use super::plan::Assigned;
use super::reclaim::Reclaim;

/// An engine with the member's reclaim.
pub(crate) struct Reclaiming {
    inner: Arc<dyn Engine>,
    reclaim: Arc<Reclaim>,
}

impl Reclaiming {
    /// `inner`, with `reclaim` run beside it.
    pub(crate) fn new(inner: Arc<dyn Engine>, reclaim: Arc<Reclaim>) -> Self {
        Self { inner, reclaim }
    }
}

impl Engine for Reclaiming {
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.inner.open(state, assigned)
    }

    fn prepare(&self, state: &ClusterState, assigned: &Assigned) -> Prepared {
        self.inner.prepare(state, assigned)
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.inner.promote(state, assigned)
    }

    fn close(&self, shard: &ShardId) {
        self.inner.close(shard);
    }

    fn drop_deleted(&self, shard: &ShardId) {
        self.inner.drop_deleted(shard);
    }

    fn forget_deleted(&self, state: &ClusterState) {
        self.inner.forget_deleted(state);
        self.reclaim.saw(state);
    }

    fn tidy(&self) {
        self.inner.tidy();
        self.reclaim.tidy();
    }

    fn lost(&self) -> Vec<super::engine::Lost> {
        self.inner.lost()
    }

    fn closes_at_once(&self) -> usize {
        self.inner.closes_at_once()
    }

    fn opens_at_once(&self) -> usize {
        self.inner.opens_at_once()
    }

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        self.inner.writes(shard)
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.inner.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.inner.get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.inner.search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.inner.refresh(shard)
    }

    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        self.inner.verify_close(ask)
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.inner.stats(shard, flags)
    }
}

/// `inner` with the reclaim of member `local` (its stock node id) over
/// `bucket`, reading the state `applied` gives.
///
/// # Errors
///
/// The head registers not built for the bucket's base.
pub(crate) fn reclaiming(
    inner: Arc<dyn Engine>,
    bucket: &super::Bucket,
    local: &str,
    applied: super::closed::Applied,
) -> Result<Reclaiming, String> {
    let base = &bucket.config.base;
    let heads = bucket
        .registers
        .head_registers(Arc::clone(&bucket.store), base)
        .map_err(|e| format!("the shard heads: {e}"))?;
    let stores = super::reclaim::Stores {
        store: Arc::clone(&bucket.store),
        shard_registers: bucket.registers.shards_elsewhere().cloned(),
        heads,
        // ALLOC: the base, once.
        base: base.clone(),
    };
    let clock = (Arc::clone(&bucket.clock), bucket.membership.ttl_millis());
    let reclaim = Reclaim::new(local, stores, clock, applied);
    Ok(Reclaiming::new(inner, Arc::new(reclaim)))
}
