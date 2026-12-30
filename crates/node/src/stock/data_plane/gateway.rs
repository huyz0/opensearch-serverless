//! The gateway allocator's questions to a member: which copy of a shard it
//! holds, and what files (spec `docs/specs/stock-shard-lifecycle`).
//!
//! A `hybrid` or `ebs` copy lives in the bucket, not on a member's disk, so
//! a member whose engine opens copies of a mode holds every in-sync copy
//! of that mode alike. For an index its applied metadata marks with a mode
//! it serves, it answers the in-sync allocation id routed to it, else the
//! first in-sync id, primary when its writer holds the shard now. Where
//! the copies are routed does not decide it: after a full restart every
//! copy is unassigned, and after a node leaves the member's state may
//! still route copies to it. An index the state does not mark, a mode not
//! served here, a shard with no in-sync copy and an engine that opens no
//! copy are held nowhere. The manager keeps a node's answer until the
//! shard starts or fails, but asks a node again that refused, so what the
//! member's state may be behind on is refused, for the whole request: no
//! state applied, a state without the index, or another uuid of the name.
//! The engine is set before the member joins, so it never answers held
//! nowhere for want of its bucket. The store listing of a marked index is
//! always empty.
//!
//! A stock copy, of an index the state does not mark, lives on the
//! member's own disk when it holds stock shards: the started answer is
//! the copy's shard state file, and the store listing its last commit's
//! files, as Java answers both from the shard's path
//! (`TransportNodesListGatewayStartedShards`,
//! `TransportNodesListShardStoreMetadata`). A member holding none answers
//! such a shard held nowhere and lists nothing. No answer makes a request.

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
use super::super::catalog::view::UUID_KEY;
use super::super::committed::Committed;
use super::super::placement::Placement;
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

/// The stock copies a member keeps on its own disk, as the gateway
/// allocator asks after them.
pub(crate) trait OnDisk: Send + Sync {
    /// What the disk holds of `shard`: its shard state's allocation id and
    /// primary flag, with why its files do not open when they do not;
    /// `None` for no copy of this incarnation of the index.
    fn started(&self, shard: &ShardId) -> Option<GatewayStartedShard>;

    /// The files of the last commit of `shard`'s copy and the copy's peer
    /// recovery leases; `None` for no copy.
    fn listing(&self, shard: &ShardId) -> Option<StoreFilesMetadata>;
}

/// Answers one gateway action for the member `local`.
struct Gateway {
    action: Action,
    local: DiscoveryNode,
    placement: Placement,
    committed: Arc<Committed>,
    engine: Arc<dyn Engine>,
    disk: Option<Arc<dyn OnDisk>>,
}

/// Adds the four gateway actions, answered for `local`, serving the modes
/// `placement` names, from the applied state `committed` holds, what
/// `engine` writes and the stock copies on `disk`.
pub(crate) fn add(
    handlers: &mut Handlers,
    (local, placement): (&DiscoveryNode, &Placement),
    committed: &Arc<Committed>,
    (engine, disk): (&Arc<dyn Engine>, Option<&Arc<dyn OnDisk>>),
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
                placement: placement.clone(),
                committed: Arc::clone(committed),
                engine: Arc::clone(engine),
                disk: disk.cloned(),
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
                let shard = self.started(state.as_deref(), &asked.shard)?;
                NodeGatewayStartedShards { node, shard }.write(out)
            }
            Action::StartedBatch => {
                let asked = BatchRequest::read(input).map_err(bad)?;
                let state = self.committed.get();
                let shards = unique(asked)
                    .map(|shard| {
                        let answer = self.started(state.as_deref(), &shard)?;
                        Ok((shard, Some(answer)))
                    })
                    .collect::<Result<_, RemoteException>>()?;
                NodeGatewayStartedShardsBatch { node, shards }.write(out)
            }
            Action::Store => {
                let asked = ShardRequest::read(input).map_err(bad)?;
                let state = self.committed.get();
                let store = self.listing(state.as_deref(), asked.shard);
                NodeStoreFilesMetadata { node, store }.write(out)
            }
            Action::StoreBatch => {
                let asked = BatchRequest::read(input).map_err(bad)?;
                let state = self.committed.get();
                let shards = unique(asked)
                    .map(|shard| {
                        let store = self.listing(state.as_deref(), shard.clone());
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
        written.map_err(|e| refuse::illegal_state(format!("the gateway answer: {e}")))
    }
}

impl Gateway {
    /// What the member holds of `shard` by `state`.
    ///
    /// # Errors
    ///
    /// No state applied, one without the index, or one with another
    /// incarnation of its name: it may be behind the manager's.
    fn started(
        &self,
        state: Option<&ClusterState>,
        shard: &ShardId,
    ) -> Result<GatewayStartedShard, RemoteException> {
        let name = shard.index.name.as_str();
        let Some(state) = state else {
            return Err(refuse::illegal_state(format!(
                "[{}] has applied no cluster state yet: ask again for [{name}][{}]",
                self.local.name, shard.id
            )));
        };
        let Some(metadata) = state.metadata.indices.get(name) else {
            return Err(refuse::illegal_state(format!(
                "[{}] has not applied the metadata of [{name}] yet (state version {})",
                self.local.name, state.version
            )));
        };
        let nothing = GatewayStartedShard::default();
        let marked = marker::marked(&metadata.settings);
        let served = match &marked {
            Ok(Some(storage)) => self.placement.serves_mode(storage.name()),
            _ => false,
        };
        let uuid = metadata.settings.get(UUID_KEY);
        if uuid != Some(shard.index.uuid.as_str()) {
            return Err(refuse::illegal_state(format!(
                "[{}] knows [{name}] as uuid [{}], not [{}] (state version {})",
                self.local.name,
                uuid.unwrap_or_default(),
                shard.index.uuid,
                state.version
            )));
        }
        if matches!(marked, Ok(None)) {
            let on_disk = self.disk.as_ref().and_then(|disk| disk.started(shard));
            return Ok(on_disk.unwrap_or(nothing));
        }
        if !served {
            return Ok(nothing);
        }
        let Some(ids) = metadata.in_sync_allocation_ids.get(&shard.id) else {
            return Ok(nothing);
        };
        let Some(primary) = self.engine.writes(shard) else {
            return Ok(nothing);
        };
        let routed = state
            .routing_table
            .indices
            .get(name)
            .and_then(|table| table.shards.get(&shard.id))
            .into_iter()
            .flat_map(|copies| copies.shards.iter())
            .filter(|copy| copy.current_node_id.as_deref() == Some(self.local.id.as_str()))
            .filter_map(|copy| copy.allocation_id.as_ref())
            .map(|allocation| &allocation.id)
            .find(|id| ids.contains(id));
        // ALLOC: one allocation id a shard asked.
        let Some(allocation_id) = routed.or_else(|| ids.as_slice().first()).cloned() else {
            return Ok(nothing);
        };
        Ok(GatewayStartedShard {
            allocation_id: Some(allocation_id),
            primary,
            store_exception: None,
            checkpoint: None,
        })
    }
}

impl Gateway {
    /// What the member lists of `shard` by `state`: a stock copy's last
    /// commit, when the state knows the index unmarked under the shard's
    /// uuid and the disk holds one; else nothing.
    fn listing(&self, state: Option<&ClusterState>, shard: ShardId) -> StoreFilesMetadata {
        let stock = state
            .and_then(|s| s.metadata.indices.get(&shard.index.name))
            .is_some_and(|m| {
                m.settings.get(UUID_KEY) == Some(shard.index.uuid.as_str())
                    && matches!(marker::marked(&m.settings), Ok(None))
            });
        let listed = stock
            .then(|| self.disk.as_ref().and_then(|disk| disk.listing(&shard)))
            .flatten();
        listed.unwrap_or_else(|| empty(shard))
    }
}

/// The shards `asked` names, each once: the Java asks from a map, so a
/// shard is never named twice, and a request that did would still get
/// one answer a shard.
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
