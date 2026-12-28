//! The engine of a member holding stock shards: each copy goes to the
//! engine of its index's kind. A copy of an index marked for a storage
//! mode goes to the serverless engines; any other is a stock copy.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::data_plane::{Assigned, Engine, Prepared};
use super::super::placement::is_marked;
use super::super::shard_actions::{CloseAsk, SearchAsk, Searched};
use super::shards::StockShards;

/// The serverless engines and the stock one.
pub(crate) struct Split {
    /// The engines of copies of marked indices.
    pub(crate) marked: Arc<dyn Engine>,
    /// The stock copies.
    pub(crate) stock: Arc<StockShards>,
}

impl Split {
    /// The engine of `assigned`'s index in `state`.
    fn of(&self, state: &ClusterState, assigned: &Assigned) -> &dyn Engine {
        let marked = state
            .metadata
            .indices
            .get(&assigned.shard.index.name)
            .is_none_or(|index| is_marked(&index.settings));
        if marked {
            self.marked.as_ref()
        } else {
            self.stock.as_ref()
        }
    }

    /// The engine holding `shard`: the stock one when it holds it.
    fn holding(&self, shard: &ShardId) -> &dyn Engine {
        if self.stock.slot(shard).is_some() {
            self.stock.as_ref()
        } else {
            self.marked.as_ref()
        }
    }

    /// The engine holding `index`'s `shard`, as a request names it.
    fn named(&self, index: &str, uuid: Option<&str>, shard: i32) -> &dyn Engine {
        if self.stock.named(index, uuid, shard).is_some() {
            self.stock.as_ref()
        } else {
            self.marked.as_ref()
        }
    }
}

impl Engine for Split {
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.of(state, assigned).open(state, assigned)
    }

    fn prepare(&self, state: &ClusterState, assigned: &Assigned) -> Prepared {
        self.of(state, assigned).prepare(state, assigned)
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.of(state, assigned).promote(state, assigned)
    }

    fn close(&self, shard: &ShardId) {
        self.holding(shard).close(shard);
    }

    fn drop_deleted(&self, shard: &ShardId) {
        // A deleted copy's files are removed even when it was never opened.
        self.stock.drop_deleted(shard);
        self.marked.drop_deleted(shard);
    }

    fn forget_deleted(&self, state: &ClusterState) {
        self.stock.forget_deleted(state);
        self.marked.forget_deleted(state);
    }

    fn tidy(&self) {
        self.marked.tidy();
        self.stock.tidy();
    }

    fn closes_at_once(&self) -> usize {
        self.marked.closes_at_once()
    }

    fn opens_at_once(&self) -> usize {
        self.marked.opens_at_once()
    }

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        self.marked.writes(shard)
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        let engine = self.named(&request.index, request.index_uuid.as_deref(), request.shard);
        engine.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.named(&request.index, request.index_uuid.as_deref(), request.shard)
            .get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.holding(ask.shard).search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.holding(shard).refresh(shard)
    }

    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        self.holding(&ask.shard).verify_close(ask)
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.holding(shard).stats(shard, flags)
    }
}
