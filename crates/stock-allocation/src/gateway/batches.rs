//! Putting unassigned copies into batches, keeping each batch's copies
//! current, and taking shards out of them.
//!
//! Ported from `ShardsBatchGatewayAllocator.java` at 3.10.0
//! (`createAndUpdateBatches`, `refreshShardBatches`,
//! `safelyRemoveShardFromBothBatch`, `ensureAsyncFetchStorePrimaryRecency`,
//! `clearCacheForBatchPrimary`). A batch's shards are ordered as a
//! `HashMap` filled one shard at a time; Java copies them from a reused,
//! larger map, which can order shards of one bucket otherwise in the last
//! batch. Only the order of shards in a fetch request differs, not a
//! decision.

use std::collections::{HashMap, HashSet};

use oss_stock_cluster_state::wire::settings::Settings;

use super::fetch::Fetcher;
use super::{Batch, BatchShard, Batches, GatewayCache};
use crate::allocation::RoutingAllocation;
use crate::copy::{Copy, ShardId};
use crate::error::AllocationError;
use crate::java_order::{HashOrder, Table, shard_hash};

/// `cluster.allocator.gateway.batch_size`.
const BATCH_SIZE: &str = "cluster.allocator.gateway.batch_size";
const DEFAULT_BATCH_SIZE: usize = 2000;
/// `index.data_path`.
const DATA_PATH: &str = "index.data_path";

fn hash_of(shard: &ShardId) -> i32 {
    shard_hash(&shard.index.name, &shard.index.uuid, shard.id)
}

/// The batch size, as `GATEWAY_ALLOCATOR_BATCH_SIZE` reads it (1 to 10000).
fn batch_size(settings: &Settings) -> Result<usize, AllocationError> {
    let Some(value) = settings.get(BATCH_SIZE) else {
        return Ok(DEFAULT_BATCH_SIZE);
    };
    let parsed: i64 = value.parse().map_err(|_| {
        AllocationError::setting(
            BATCH_SIZE,
            format!("Failed to parse value [{value}] for setting [{BATCH_SIZE}]"),
        )
    })?;
    if parsed < 1 {
        return Err(AllocationError::setting(
            BATCH_SIZE,
            format!("Failed to parse value [{value}] for setting [{BATCH_SIZE}] must be >= 1"),
        ));
    }
    if parsed > 10_000 {
        return Err(AllocationError::setting(
            BATCH_SIZE,
            format!("Failed to parse value [{value}] for setting [{BATCH_SIZE}] must be <= 10000"),
        ));
    }
    Ok(usize::try_from(parsed).unwrap_or(DEFAULT_BATCH_SIZE))
}

impl GatewayCache {
    pub(super) fn batches_mut(&mut self, primary: bool) -> &mut Batches {
        if primary {
            &mut self.started
        } else {
            &mut self.store
        }
    }

    /// `createAndUpdateBatches`: every unassigned copy of the kind not yet
    /// batched goes into a new batch; batched ones get their latest
    /// routing; a batched shard no longer unassigned or initialising
    /// leaves its batch. Returns the batches to assign, in the order the
    /// batch map iterates them.
    pub(super) fn create_and_update(
        &mut self,
        round: &RoutingAllocation<'_>,
        primary: bool,
    ) -> Result<Vec<String>, AllocationError> {
        let size = batch_size(round.settings())?;
        let ids = &mut self.batch_ids;
        let batches = if primary {
            &mut self.started
        } else {
            &mut self.store
        };
        // ALLOC: one entry per batched shard.
        let mut batched: HashMap<ShardId, String> = HashMap::new();
        for id in batches.ids() {
            if let Some(batch) = batches.by_id.get(&id) {
                for shard in batch.shards.keys() {
                    batched.insert(shard.clone(), id.clone());
                }
            }
        }
        let mut fresh: HashOrder<ShardId> = HashOrder::new(Table::Hash);
        let mut fresh_copies: HashMap<ShardId, Copy> = HashMap::new();
        let mut to_assign: HashSet<String> = HashSet::new();
        let mut keep: HashSet<ShardId> = HashSet::new();
        for copy in round.routing_nodes().unassigned() {
            if copy.primary() != primary {
                continue;
            }
            match batched.get(&copy.shard) {
                None => {
                    fresh.insert(hash_of(&copy.shard), copy.shard.clone());
                    // A later copy of the same shard takes the earlier one's place.
                    fresh_copies.insert(copy.shard.clone(), copy.clone());
                }
                Some(id) => {
                    to_assign.insert(id.clone());
                    set_copy(batches, id, copy);
                    keep.insert(copy.shard.clone());
                }
            }
        }
        for copy in round.routing_nodes().table_copies() {
            if !copy.initializing() || copy.primary() != primary {
                continue;
            }
            if let Some(id) = batched.get(&copy.shard) {
                keep.insert(copy.shard.clone());
                set_copy(batches, id, copy);
            }
        }
        // refreshShardBatches.
        for id in batches.ids() {
            if let Some(batch) = batches.by_id.get_mut(&id) {
                let gone: Vec<ShardId> = batch
                    .order
                    .ordered()
                    .into_iter()
                    .filter(|s| !keep.contains(*s))
                    .cloned()
                    .collect();
                for shard in gone {
                    batch.remove(&shard);
                }
            }
            batches.drop_if_empty(&id);
        }
        let ordered: Vec<ShardId> = fresh.ordered().into_iter().cloned().collect();
        for chunk in ordered.chunks(size.max(1)) {
            let id = ids.next_id();
            let mut batch = Batch {
                id: id.clone(),
                order: HashOrder::new(Table::Hash),
                shards: HashMap::new(),
                fetch: Fetcher::default(),
            };
            for shard in chunk {
                let Some(copy) = fresh_copies.get(shard) else {
                    continue;
                };
                let data_path = round
                    .index(shard)?
                    .settings
                    .get(DATA_PATH)
                    .unwrap_or_default()
                    .to_owned();
                batch.order.insert(hash_of(shard), shard.clone());
                batch.shards.insert(
                    shard.clone(),
                    BatchShard {
                        copy: copy.clone(),
                        data_path,
                    },
                );
            }
            batches.add(batch);
            to_assign.insert(id);
        }
        Ok(batches
            .ids()
            .into_iter()
            .filter(|id| to_assign.contains(id))
            .collect())
    }

    /// `safelyRemoveShardFromBothBatch`.
    pub(super) fn remove_from_both(&mut self, shard: &ShardId) {
        self.started.remove_shard(shard);
        self.store.remove_shard(shard);
    }

    /// `ensureAsyncFetchStorePrimaryRecency`: when a data node is new
    /// since the last round, every store batch asks the nodes of its
    /// shards' active primaries again.
    pub(super) fn ensure_primary_recency(&mut self, round: &RoutingAllocation<'_>) {
        let seen: HashSet<String> = round
            .state()
            .nodes
            .nodes
            .iter()
            .filter(|(_, n)| n.roles.iter().any(|r| r.can_contain_data))
            .map(|(_, n)| n.ephemeral_id.clone())
            .collect();
        if seen.iter().all(|e| self.last_seen.contains(e)) {
            return;
        }
        for id in self.store.ids() {
            let Some(batch) = self.store.by_id.get_mut(&id) else {
                continue;
            };
            let nodes: Vec<String> = batch
                .shards
                .keys()
                .filter_map(|s| round.routing_nodes().active_primary(s))
                .filter_map(|c| c.node().map(str::to_owned))
                .collect();
            for node in nodes {
                batch.fetch.clear_node(&node);
            }
        }
        self.last_seen = seen;
    }
}

fn set_copy(batches: &mut Batches, id: &str, copy: &Copy) {
    if let Some(entry) = batches
        .by_id
        .get_mut(id)
        .and_then(|b| b.shards.get_mut(&copy.shard))
    {
        entry.copy = copy.clone();
    }
}
