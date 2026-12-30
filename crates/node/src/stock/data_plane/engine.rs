//! The engine behind the copies a member holds, and the shard actions'
//! view of them: a copy is served only while the ledger holds it.

use std::sync::{Arc, Mutex, PoisonError};

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::Output;

use super::super::shard_actions::{CloseAsk, Copy, SearchAsk, Searched, Shards, refuse};
use super::plan::{Assigned, Ledger};

/// Opens, promotes and closes the copies assigned here, and serves them.
pub(crate) trait Engine: Send + Sync {
    /// Opens `assigned` as `state` describes its index.
    ///
    /// # Errors
    ///
    /// Why the copy cannot be opened, the reason its failure report names.
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String>;

    /// Readies `assigned` before it opens, as copying a snapshot's files
    /// into the bucket does: asked before each [`Engine::open`], on the
    /// data plane's thread, so it never blocks. Ready by default; a
    /// wrapping engine forwards it.
    fn prepare(&self, _: &ClusterState, _: &Assigned) -> Prepared {
        Prepared::Ready
    }

    /// Makes the replica held of `assigned`'s shard its primary.
    ///
    /// # Errors
    ///
    /// As [`Engine::open`].
    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String>;

    /// Closes the copy held of `shard`.
    fn close(&self, shard: &ShardId);

    /// Lets go of the copy held of `shard`, whose index the state deleted:
    /// nothing is published, since nothing of it is read again and a late
    /// publish would write into storage being reclaimed. No default: a
    /// wrapping engine that fell back to a close would publish.
    fn drop_deleted(&self, shard: &ShardId);

    /// Forgets whatever is owed for an index `state` deleted, such as a
    /// close kept from an earlier state: called with each state before its
    /// steps. No default, for the same reason.
    fn forget_deleted(&self, state: &ClusterState);

    /// Retries what an earlier step left owed, such as a close that kept
    /// its shard held; called each time the data plane wakes.
    fn tidy(&self) {}

    /// The copies this engine let go since it was last asked because they
    /// failed while open, each once: the data plane reports them failed.
    /// None by default; a wrapping engine forwards it.
    fn lost(&self) -> Vec<Lost> {
        Vec::new()
    }

    /// How many copies may close at once when the member stops: one by
    /// default; a wrapping engine forwards it.
    fn closes_at_once(&self) -> usize {
        1
    }

    /// How many copies of one state may open at once: as many as close at
    /// once at a stop, the writer's publish pass, by default.
    fn opens_at_once(&self) -> usize {
        self.closes_at_once()
    }

    /// Whether this member's writer holds `shard` now, as the gateway
    /// allocator asks it; `None` where the engine opens no copy.
    fn writes(&self, _: &ShardId) -> Option<bool> {
        None
    }

    /// Applies `request` on the shard's writer.
    ///
    /// # Errors
    ///
    /// As [`Shards::bulk`].
    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException>;

    /// Reads one document from the shard.
    ///
    /// # Errors
    ///
    /// As [`Shards::get`].
    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException>;

    /// Runs a search's query on the shard's reader.
    ///
    /// # Errors
    ///
    /// As [`Shards::search`].
    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException>;

    /// Makes the acknowledged writes of `shard`'s primary held here
    /// visible, its commit published before it returns.
    ///
    /// # Errors
    ///
    /// As [`Shards::refresh`]: a shard whose primary is not held here is
    /// not held. No default, so an engine that wraps another cannot leave
    /// it out.
    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException>;

    /// One phase of an index close on the primary of `shard` held here.
    /// Refused by name by default; an engine that wraps another forwards
    /// it.
    ///
    /// # Errors
    ///
    /// As [`Shards::verify_close`].
    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        // ALLOC: one message per refused request.
        Err(refuse::unsupported(format!(
            "a close of [{}][{}] is not served by this engine",
            ask.shard.index.name, ask.shard.id
        )))
    }

    /// The statistics of the copy of `shard` the ledger holds here: which
    /// copies it holds is the ledger's, checked before this is asked.
    ///
    /// # Errors
    ///
    /// As [`Shards::stats`]: a copy of another incarnation of the index is
    /// not held. No default, as for [`Self::refresh`].
    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException>;
}

/// A copy an engine let go because it failed while open
/// (`IndexShard.failShard`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lost {
    /// The shard.
    pub(crate) shard: ShardId,
    /// The copy's allocation id.
    pub(crate) allocation_id: String,
    /// Why it failed.
    pub(crate) reason: String,
}

/// Whether a copy assigned here may open now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Prepared {
    /// It may.
    Ready,
    /// Not yet: the copy is planned again later, and nothing is reported.
    Pending,
    /// Never: the reason its failure report names.
    Failed(String),
}

/// The engine of a member that opens no object store: every copy assigned
/// here fails by name. A member serving no storage mode places no copy of
/// a marked index; this is the safety net if one is placed anyway.
pub(crate) struct NoBucket;

/// Why a member with no bucket fails each copy assigned to it.
pub(crate) const NO_BUCKET: &str = "this Rust stock member opens no object store yet, \
     so it cannot open a hybrid or ebs shard copy";

impl Engine for NoBucket {
    fn open(&self, _: &ClusterState, _: &Assigned) -> Result<(), String> {
        Err(NO_BUCKET.to_owned())
    }

    fn promote(&self, _: &ClusterState, _: &Assigned) -> Result<(), String> {
        Err(NO_BUCKET.to_owned())
    }

    fn close(&self, _: &ShardId) {}

    fn drop_deleted(&self, _: &ShardId) {}

    fn forget_deleted(&self, _: &ClusterState) {}

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        Err(refuse::not_held_named(
            &request.index,
            request.index_uuid.as_deref(),
            request.shard,
        ))
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        Err(refuse::not_held_named(
            &request.index,
            request.index_uuid.as_deref(),
            request.shard,
        ))
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        Err(refuse::not_held(ask.shard))
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        Err(refuse::not_held(shard))
    }

    fn stats(&self, shard: &ShardId, _: &CommonStatsFlags) -> Result<CommonStats, RemoteException> {
        Err(refuse::not_held(shard))
    }
}

/// The engine a member serving a storage mode opens once its bucket is
/// open, after its transport binds: until then, [`NoBucket`].
#[derive(Default)]
pub(crate) struct Later(std::sync::OnceLock<Arc<dyn Engine>>);

impl Later {
    /// Sets the engine: false, and nothing changed, when one is set.
    pub(crate) fn set(&self, engine: Arc<dyn Engine>) -> bool {
        self.0.set(engine).is_ok()
    }

    fn engine(&self) -> &dyn Engine {
        self.0
            .get()
            .map_or(&NoBucket as &dyn Engine, |e| e.as_ref())
    }
}

impl Engine for Later {
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.engine().open(state, assigned)
    }

    fn prepare(&self, state: &ClusterState, assigned: &Assigned) -> Prepared {
        self.engine().prepare(state, assigned)
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        self.engine().promote(state, assigned)
    }

    fn close(&self, shard: &ShardId) {
        self.engine().close(shard);
    }

    fn drop_deleted(&self, shard: &ShardId) {
        self.engine().drop_deleted(shard);
    }

    fn forget_deleted(&self, state: &ClusterState) {
        self.engine().forget_deleted(state);
    }

    fn tidy(&self) {
        self.engine().tidy();
    }

    fn lost(&self) -> Vec<Lost> {
        self.engine().lost()
    }

    fn closes_at_once(&self) -> usize {
        self.engine().closes_at_once()
    }

    fn opens_at_once(&self) -> usize {
        self.engine().opens_at_once()
    }

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        self.engine().writes(shard)
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.engine().bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.engine().get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.engine().search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.engine().refresh(shard)
    }

    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        self.engine().verify_close(ask)
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.engine().stats(shard, flags)
    }
}

/// The shard actions' view of the data plane: the copies the ledger
/// holds, served by the engine.
pub(crate) struct Held {
    pub(crate) ledger: Arc<Mutex<Ledger>>,
    pub(crate) engine: Arc<dyn Engine>,
}

impl Shards for Held {
    fn copy(&self, shard: &ShardId) -> Option<Copy> {
        self.ledger
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .copy(shard)
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        self.engine.bulk(request)
    }

    fn get(&self, request: &GetRequest) -> Result<GetResponse, RemoteException> {
        self.engine.get(request)
    }

    fn search(&self, ask: &SearchAsk<'_>) -> Result<Arc<dyn Searched>, RemoteException> {
        self.engine.search(ask)
    }

    fn refresh(&self, shard: &ShardId) -> Result<(), RemoteException> {
        self.engine.refresh(shard)
    }

    fn verify_close(&self, ask: &CloseAsk) -> Result<(), RemoteException> {
        self.engine.verify_close(ask)
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.engine.stats(shard, flags)
    }
}

/// `PeerRecoverySourceService.Actions.START_RECOVERY`.
pub(crate) const START_RECOVERY: &str = "internal:index/shard/recovery/start_recovery";

/// Refuses a peer recovery from a copy held here: a hybrid or ebs copy
/// opens from the bucket, never from a peer.
pub(crate) struct RefuseRecovery;

impl Handler for RefuseRecovery {
    fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        Err(recovery_refused())
    }
}

/// Why a peer recovery from a hybrid or ebs copy held here is refused.
pub(crate) fn recovery_refused() -> RemoteException {
    refuse::illegal_state(
        "peer recovery from a Rust node is refused: a hybrid or ebs shard copy opens from \
         the object store, never from a peer"
            .to_owned(),
    )
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
