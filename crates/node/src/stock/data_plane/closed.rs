//! Closing a hybrid or ebs index on a member: the two phases of a stock
//! close on each primary held here, and the copies of a closed index.
//!
//! A stock close puts a block of its own on the index, then asks each
//! primary twice (`indices:admin/close[s]`). The sync pass syncs the translog:
//! a serverless writer acknowledges a write only once it is durable, so
//! there is nothing to do. The verify pass checks the close's block is applied
//! here, then publishes the shard in full and checks, with its writes held
//! back, that every acknowledged write is in its published commit, as a
//! Java primary verifies its max sequence number against the global
//! checkpoint and flushes. Once the block is applied, a write reaching a
//! primary here is refused, as a Java primary's reroute phase refuses it.
//!
//! A closed index's copies are routed again, each reported started: a
//! Java data node opens them on a `NoOpEngine`, which takes no write and
//! answers no search. Here a closed copy opens nothing, so its writer's
//! head stays given back (the open copy's close gave it back), and the
//! copy reopens from the bucket like any other when the index opens.

use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::shard::ShardId;
use oss_stock_wire::stats::{CommonStats, CommonStatsFlags};
use oss_transport::actions::read::{GetRequest, GetResponse};
use oss_transport::actions::write::{BulkRequest, BulkResponse};
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{CloseAsk, SearchAsk, Searched, refuse};
use super::engine::{Engine, Prepared};
use super::plan::Assigned;

/// `MetadataIndexStateService.INDEX_CLOSED_BLOCK_ID`: the id of the block
/// a close puts on an index, before it closes and after.
pub(crate) const INDEX_CLOSED_BLOCK_ID: i32 = 4;

/// `IndexMetadata.State.CLOSE`'s id.
const CLOSE: u8 = 1;

/// The state this member applied last, if any.
pub(crate) type Applied = Arc<dyn Fn() -> Option<Arc<ClusterState>> + Send + Sync>;

/// Publishes a held primary's shard in full and checks nothing it
/// acknowledged is left out, by index uuid and shard number
/// (`WriterRole::verify_published`).
pub(crate) type Publish = Arc<dyn Fn(&str, u32) -> Result<(), String> + Send + Sync>;

/// An engine that closes indices: see the module.
pub(crate) struct Closing {
    inner: Arc<dyn Engine>,
    applied: Applied,
    publish: Publish,
}

impl Closing {
    /// Closes the indices whose copies `inner` opens, reading blocks from
    /// `applied` and verifying a primary with `publish`.
    pub(crate) fn new(inner: Arc<dyn Engine>, applied: Applied, publish: Publish) -> Self {
        Self {
            inner,
            applied,
            publish,
        }
    }

    /// Closes the indices `writers` opens, its writer verifying a primary.
    pub(crate) fn over(writers: super::Writers, applied: Applied) -> Self {
        let role = Arc::clone(&writers.role);
        let publish: Publish =
            Arc::new(move |uuid: &str, shard: u32| role.verify_published(uuid, shard));
        Self::new(Arc::new(writers), applied, publish)
    }

    /// The close's block on `index` in the applied state, by id and,
    /// where `uuid` is given, uuid.
    fn blocked(&self, index: &str, id: i32, uuid: Option<&str>) -> bool {
        (self.applied)().is_some_and(|state| {
            state.blocks.indices.get(index).is_some_and(|set| {
                set.as_slice().iter().any(|block| {
                    block.id == id && uuid.is_none_or(|u| block.uuid.as_deref() == Some(u))
                })
            })
        })
    }
}

/// Whether `state` holds `assigned`'s index closed.
fn closed(state: &ClusterState, assigned: &Assigned) -> bool {
    state
        .metadata
        .indices
        .get(&assigned.shard.index.name)
        .is_some_and(|index| {
            index.state == CLOSE
                && index.settings.get("index.uuid") == Some(&assigned.shard.index.uuid)
        })
}

impl Engine for Closing {
    fn open(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        if closed(state, assigned) {
            return Ok(());
        }
        self.inner.open(state, assigned)
    }

    fn prepare(&self, state: &ClusterState, assigned: &Assigned) -> Prepared {
        if closed(state, assigned) {
            return Prepared::Ready;
        }
        self.inner.prepare(state, assigned)
    }

    fn promote(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        if closed(state, assigned) {
            return Ok(());
        }
        self.inner.promote(state, assigned)
    }

    fn close(&self, shard: &ShardId) {
        self.inner.close(shard);
    }

    fn tidy(&self) {
        self.inner.tidy();
    }

    fn writes(&self, shard: &ShardId) -> Option<bool> {
        self.inner.writes(shard)
    }

    fn bulk(&self, request: BulkRequest<'_>) -> Result<BulkResponse, RemoteException> {
        if self.blocked(&request.index, INDEX_CLOSED_BLOCK_ID, None) {
            // ALLOC: one message per refused request.
            return Err(refuse::illegal_state(format!(
                "index [{}] is blocked by [{INDEX_CLOSED_BLOCK_ID}]: it is closing or closed",
                request.index
            )));
        }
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
        let shard = &ask.shard;
        if !self.blocked(&shard.index.name, ask.block_id, ask.block_uuid.as_deref()) {
            // ALLOC: one message per refused request.
            return Err(refuse::illegal_state(format!(
                "Index shard [{}][{}] must be blocked by [{}] before closing",
                shard.index.name, shard.id, ask.block_id
            )));
        }
        if ask.phase1 {
            // Every write acknowledged here is already durable.
            return Ok(());
        }
        let number = u32::try_from(shard.id).map_err(|_| refuse::not_held(shard))?;
        (self.publish)(&shard.index.uuid, number).map_err(|why| {
            // ALLOC: one message per refused request.
            refuse::illegal_state(format!(
                "index shard [{}][{}] cannot close: {why}",
                shard.index.name, shard.id
            ))
        })
    }

    fn stats(
        &self,
        shard: &ShardId,
        flags: &CommonStatsFlags,
    ) -> Result<CommonStats, RemoteException> {
        self.inner.stats(shard, flags)
    }
}
