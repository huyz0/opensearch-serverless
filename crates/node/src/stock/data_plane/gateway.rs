//! The gateway allocator's questions to a member: which copy of a shard it
//! holds, and what files (spec `docs/specs/stock-shard-lifecycle`, part
//! 2b-4).
//!
//! A `hybrid` or `ebs` copy lives in the bucket, not on a member's disk, so
//! a member whose engine opens copies holds every in-sync copy alike: for a
//! marked index it answers the in-sync allocation id routed to it, else
//! the first in-sync id of the applied state, primary when its writer
//! holds the shard now, so the manager puts a primary back where its head
//! already is. A member that opens no copy, an index the state does not
//! mark, another incarnation of the name, or a shard with no in-sync copy
//! answers that it holds nothing. The store listing is always empty: no
//! member's files match a copy better than another's, so the replica
//! allocator places by its deciders alone. No answer makes a request, and
//! each shard asked is answered once.

use std::collections::HashSet;
use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_wire::gateway::{
    BatchRequest, GatewayStartedShard, MetadataSnapshot, NodeGatewayStartedShards,
    NodeGatewayStartedShardsBatch, NodeStoreFilesMetadata, NodeStoreFilesMetadataBatch,
    ShardRequest, StoreFilesEntry, StoreFilesMetadata, actions,
};
use oss_stock_wire::shard::ShardId;
use oss_transport::exception::RemoteException;
use oss_transport::node::DiscoveryNode;
use oss_transport::server::{Handler, Handlers, Request};
use oss_transport::stream::{Input, Output};

use super::super::catalog::marker;
use super::super::committed::Committed;
use super::super::shard_actions::refuse;
use super::engine::Engine;

/// Which gateway action a handler answers.
#[derive(Clone, Copy)]
enum Action {
    Started,
    StartedBatch,
    Store,
    StoreBatch,
}

/// Answers one gateway action for the member `local`.
struct Gateway {
    action: Action,
    local: DiscoveryNode,
    committed: Arc<Committed>,
    engine: Arc<dyn Engine>,
}

/// Adds the four gateway actions, answered for `local` from the applied
/// state `committed` holds and what `engine` writes.
pub(crate) fn add(
    handlers: &mut Handlers,
    local: &DiscoveryNode,
    committed: &Arc<Committed>,
    engine: &Arc<dyn Engine>,
) {
    for (name, action) in [
        (actions::STARTED_SHARDS, Action::Started),
        (actions::STARTED_SHARDS_BATCH, Action::StartedBatch),
        (actions::SHARD_STORE, Action::Store),
        (actions::SHARD_STORE_BATCH, Action::StoreBatch),
    ] {
        handlers.insert(
            name.to_owned(),
            Arc::new(Gateway {
                action,
                local: local.clone(),
                committed: Arc::clone(committed),
                engine: Arc::clone(engine),
            }),
        );
    }
}

impl Handler for Gateway {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let input = &mut Input::new(request.message);
        let bad = |e: oss_stock_wire::Error| refuse::malformed(&e);
        let node = self.local.clone();
        let written = match self.action {
            Action::Started => {
                let asked = ShardRequest::read(input).map_err(bad)?;
                let state = self.committed.get();
                let shard = self.started(state.as_deref(), &asked.shard);
                NodeGatewayStartedShards { node, shard }.write(out)
            }
            Action::StartedBatch => {
                let asked = BatchRequest::read(input).map_err(bad)?;
                let state = self.committed.get();
                let shards = unique(asked)
                    .map(|shard| {
                        let answer = self.started(state.as_deref(), &shard);
                        (shard, Some(answer))
                    })
                    .collect();
                NodeGatewayStartedShardsBatch { node, shards }.write(out)
            }
            Action::Store => {
                let asked = ShardRequest::read(input).map_err(bad)?;
                let store = empty(asked.shard);
                NodeStoreFilesMetadata { node, store }.write(out)
            }
            Action::StoreBatch => {
                let asked = BatchRequest::read(input).map_err(bad)?;
                let shards = unique(asked)
                    .map(|shard| {
                        let store = empty(shard.clone());
                        let entry = StoreFilesEntry {
                            store,
                            exception: None,
                        };
                        (shard, Some(entry))
                    })
                    .collect();
                NodeStoreFilesMetadataBatch { node, shards }.write(out)
            }
        };
        written.map_err(bad)
    }
}

impl Gateway {
    /// What the member holds of `shard` by `state`.
    fn started(&self, state: Option<&ClusterState>, shard: &ShardId) -> GatewayStartedShard {
        let nothing = GatewayStartedShard::default();
        let Some(state) = state else {
            return nothing;
        };
        let Some(allocation_id) = in_sync(state, shard, &self.local.id) else {
            return nothing;
        };
        let Some(primary) = self.engine.writes(shard) else {
            return nothing;
        };
        GatewayStartedShard {
            allocation_id: Some(allocation_id),
            primary,
            store_exception: None,
            checkpoint: None,
        }
    }
}

/// The in-sync allocation id the member `local` answers for `shard` by
/// `state`: the copy routed to it when that one is in sync, else the
/// first; `None` for an index the state does not mark, another
/// incarnation of the name, or a shard with no in-sync copy.
fn in_sync(state: &ClusterState, shard: &ShardId, local: &str) -> Option<String> {
    let name = shard.index.name.as_str();
    let metadata = state.metadata.indices.get(name)?;
    if !matches!(marker::marked(&metadata.settings), Ok(Some(_))) {
        return None;
    }
    let table = state.routing_table.indices.get(name)?;
    if table.index.uuid != shard.index.uuid {
        return None;
    }
    let ids = metadata.in_sync_allocation_ids.get(&shard.id)?;
    let routed = table
        .shards
        .get(&shard.id)
        .into_iter()
        .flat_map(|copies| copies.shards.iter())
        .filter(|copy| copy.current_node_id.as_deref() == Some(local))
        .filter_map(|copy| copy.allocation_id.as_ref())
        .map(|allocation| &allocation.id)
        .find(|id| ids.contains(id));
    // ALLOC: one allocation id a shard asked.
    routed.or_else(|| ids.as_slice().first()).cloned()
}

/// The shards `asked` names, each once, in its order: the Java reads the
/// answer into a map, so a shard named twice must be answered once.
fn unique(asked: BatchRequest) -> impl Iterator<Item = ShardId> {
    // ALLOC: one id a shard asked, bounded by the request's bytes.
    let mut seen = HashSet::with_capacity(asked.shards.len());
    asked
        .shards
        .into_iter()
        .map(|(shard, _)| shard)
        .filter(move |shard| seen.insert(shard.clone()))
}

/// An empty listing of `shard`: no files, no commit data, no leases.
fn empty(shard: ShardId) -> StoreFilesMetadata {
    StoreFilesMetadata {
        shard,
        snapshot: MetadataSnapshot {
            files: Vec::new(),
            commit_user_data: Vec::new(),
            num_docs: 0,
        },
        leases: Vec::new(),
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
pub(super) mod tests;
