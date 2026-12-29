//! One shard copy as the allocator holds it, and the moves between its
//! states.
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/ShardRouting.java`
//! (the state changes) and `AllocationId.java` at 3.10.0. A [`Copy`](struct@Copy) is the
//! wire [`ShardRouting`] with the shard it belongs to and the monotonic time
//! it became unassigned, which Java keeps beside the wire fields.

use oss_stock_cluster_state::routing::Index;
use oss_stock_cluster_state::routing::recovery::RecoverySource;
use oss_stock_cluster_state::routing::shard::{AllocationId, ShardRouting, UnassignedInfo, state};

/// A shard: its index and number (`ShardId`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShardId {
    /// The index.
    pub index: Index,
    /// The shard number.
    pub id: i32,
}

impl ShardId {
    /// The shard `id` of `index`.
    pub fn new(index: &Index, id: i32) -> Self {
        Self {
            index: index.clone(),
            id,
        }
    }
}

impl std::fmt::Display for ShardId {
    /// `ShardId.toString`: `[name][id]`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}][{}]", self.index.name, self.id)
    }
}

/// `UNAVAILABLE_EXPECTED_SHARD_SIZE`.
pub const UNAVAILABLE_SIZE: i64 = -1;

/// One shard copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    /// The shard.
    pub shard: ShardId,
    /// Its routing, as the wire carries it.
    pub routing: ShardRouting,
    /// When it became unassigned on the monotonic clock, in nanos: only
    /// meaningful while it carries an unassigned info.
    pub unassigned_nanos: i64,
}

impl Copy {
    /// Whether it is the primary.
    pub fn primary(&self) -> bool {
        self.routing.primary
    }

    /// Whether it serves searches only.
    pub fn search_only(&self) -> bool {
        self.routing.search_only
    }

    /// The node holding it.
    pub fn node(&self) -> Option<&str> {
        self.routing.current_node_id.as_deref()
    }

    /// The other end of its relocation: the target's node for a source,
    /// the source's node for a target.
    pub fn relocating_node(&self) -> Option<&str> {
        self.routing.relocating_node_id.as_deref()
    }

    /// Its allocation id.
    pub fn allocation_id(&self) -> Option<&str> {
        self.routing.allocation_id.as_ref().map(|a| a.id.as_str())
    }

    /// Its allocation's relocation id.
    pub fn relocation_id(&self) -> Option<&str> {
        self.routing
            .allocation_id
            .as_ref()
            .and_then(|a| a.relocation_id.as_deref())
    }

    /// `unassigned()`.
    pub fn unassigned(&self) -> bool {
        self.routing.state == state::UNASSIGNED
    }

    /// `initializing()`.
    pub fn initializing(&self) -> bool {
        self.routing.state == state::INITIALIZING
    }

    /// `started()`.
    pub fn started(&self) -> bool {
        self.routing.state == state::STARTED
    }

    /// `relocating()`.
    pub fn relocating(&self) -> bool {
        self.routing.state == state::RELOCATING
    }

    /// `active()`: started or relocating.
    pub fn active(&self) -> bool {
        self.started() || self.relocating()
    }

    /// `assignedToNode()`.
    pub fn assigned(&self) -> bool {
        self.routing.current_node_id.is_some()
    }

    /// `isRelocationTarget()`.
    pub fn is_relocation_target(&self) -> bool {
        self.initializing() && self.routing.relocating_node_id.is_some()
    }

    /// Whether it is this copy, by allocation id.
    pub fn same_allocation(&self, other: &Copy) -> bool {
        self.shard == other.shard
            && self.allocation_id().is_some()
            && self.allocation_id() == other.allocation_id()
    }

    /// Its unassigned info.
    pub fn unassigned_info(&self) -> Option<&UnassignedInfo> {
        self.routing.unassigned_info.as_ref()
    }

    fn with(&self, routing: ShardRouting) -> Self {
        Self {
            shard: self.shard.clone(),
            routing,
            unassigned_nanos: self.unassigned_nanos,
        }
    }

    /// `getTargetRelocatingShard`: the initializing copy a relocation makes
    /// on its target node.
    pub fn relocation_target(&self) -> Option<Self> {
        if !self.relocating() {
            return None;
        }
        let id = self.routing.allocation_id.as_ref()?;
        let target = ShardRouting {
            current_node_id: self.routing.relocating_node_id.clone(),
            relocating_node_id: self.routing.current_node_id.clone(),
            primary: self.routing.primary,
            search_only: self.routing.search_only,
            state: state::INITIALIZING,
            recovery_source: Some(if self.routing.search_only {
                RecoverySource::EmptyStore
            } else {
                RecoverySource::Peer
            }),
            unassigned_info: self.routing.unassigned_info.clone(),
            // newTargetRelocation: the target's id is the source's relocation id.
            allocation_id: Some(allocation(
                id.relocation_id.clone().unwrap_or_default(),
                Some(id.id.clone()),
            )),
            expected_shard_size: Some(self.size()),
        };
        Some(self.with(target))
    }

    fn size(&self) -> i64 {
        self.routing.expected_shard_size.unwrap_or(UNAVAILABLE_SIZE)
    }

    /// `updateUnassigned`.
    pub fn update_unassigned(&self, info: UnassignedInfo, source: RecoverySource) -> Self {
        let mut routing = self.routing.clone();
        routing.unassigned_info = Some(info);
        routing.recovery_source = Some(source);
        self.with(routing)
    }

    /// `moveToUnassigned`, unassigned at `nanos`.
    pub fn move_to_unassigned(&self, info: UnassignedInfo, nanos: i64) -> Self {
        let recovery_source = if self.active() {
            if self.primary() || self.search_only() {
                RecoverySource::ExistingStore {
                    bootstrap_new_history_uuid: false,
                }
            } else {
                RecoverySource::Peer
            }
        } else {
            self.routing
                .recovery_source
                .clone()
                .unwrap_or(RecoverySource::Peer)
        };
        Self {
            shard: self.shard.clone(),
            routing: ShardRouting {
                current_node_id: None,
                relocating_node_id: None,
                primary: self.routing.primary,
                search_only: self.routing.search_only,
                state: state::UNASSIGNED,
                recovery_source: Some(recovery_source),
                unassigned_info: Some(info),
                allocation_id: None,
                expected_shard_size: None,
            },
            unassigned_nanos: nanos,
        }
    }

    /// `initialize`: onto `node`, with `existing` as its allocation id or a
    /// new one.
    pub fn initialize(
        &self,
        node: &str,
        existing: Option<&str>,
        new_id: String,
        size: i64,
    ) -> Self {
        let mut routing = self.routing.clone();
        routing.current_node_id = Some(node.to_owned());
        routing.state = state::INITIALIZING;
        routing.allocation_id = Some(allocation(existing.map_or(new_id, str::to_owned), None));
        routing.expected_shard_size = Some(size);
        self.with(routing)
    }

    /// `relocate`: to `node`, with `relocation_id` for the target.
    pub fn relocate(&self, node: &str, size: i64, relocation_id: String) -> Self {
        let mut routing = self.routing.clone();
        routing.relocating_node_id = Some(node.to_owned());
        routing.state = state::RELOCATING;
        routing.unassigned_info = None;
        routing.allocation_id = Some(allocation(
            self.allocation_id().unwrap_or_default().to_owned(),
            Some(relocation_id),
        ));
        routing.expected_shard_size = Some(size);
        self.with(routing)
    }

    /// `cancelRelocation`: back to started.
    pub fn cancel_relocation(&self) -> Self {
        let mut routing = self.routing.clone();
        routing.relocating_node_id = None;
        routing.state = state::STARTED;
        routing.unassigned_info = None;
        routing.allocation_id = Some(self.plain_allocation());
        routing.expected_shard_size = None;
        self.with(routing)
    }

    /// `removeRelocationSource`: a replica target that recovers on its own.
    pub fn remove_relocation_source(&self) -> Self {
        let mut routing = self.routing.clone();
        routing.relocating_node_id = None;
        routing.allocation_id = Some(self.plain_allocation());
        self.with(routing)
    }

    /// `reinitializeReplicaShard`, under `new_id`.
    pub fn reinitialize_replica(&self, new_id: String) -> Self {
        let mut routing = self.routing.clone();
        routing.relocating_node_id = None;
        routing.allocation_id = Some(allocation(new_id, None));
        self.with(routing)
    }

    /// `moveToStarted`.
    pub fn move_to_started(&self) -> Self {
        let mut routing = self.routing.clone();
        routing.relocating_node_id = None;
        routing.state = state::STARTED;
        routing.recovery_source = None;
        routing.unassigned_info = None;
        routing.allocation_id = Some(self.plain_allocation());
        routing.expected_shard_size = None;
        self.with(routing)
    }

    /// `moveActiveReplicaToPrimary`.
    pub fn move_active_replica_to_primary(&self) -> Self {
        let mut routing = self.routing.clone();
        routing.primary = true;
        routing.search_only = false;
        self.with(routing)
    }

    /// `moveUnassignedFromPrimary`: a demoted primary recovers from a peer.
    pub fn move_unassigned_from_primary(&self) -> Self {
        let mut routing = self.routing.clone();
        routing.primary = false;
        routing.search_only = false;
        routing.recovery_source = Some(RecoverySource::Peer);
        self.with(routing)
    }

    /// The allocation id without its relocation (`cancelRelocation`,
    /// `finishRelocation`).
    fn plain_allocation(&self) -> AllocationId {
        allocation(self.allocation_id().unwrap_or_default().to_owned(), None)
    }
}

fn allocation(id: String, relocation_id: Option<String>) -> AllocationId {
    AllocationId {
        id,
        relocation_id,
        split_child_ids: None,
        parent_id: None,
    }
}

#[cfg(test)]
#[path = "copy_tests.rs"]
mod tests;
