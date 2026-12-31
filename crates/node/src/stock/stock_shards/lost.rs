//! A stock copy held here that fails while open is let go and reported
//! failed to the manager, as Java's `IndexShard.failShard` closes the shard
//! and `ShardStateAction.localShardFailed` tells the manager: an engine
//! failing a write, a refresh, a flush or a search, a replica phase whose
//! engine failed, a term transition that failed. The copy is shut and
//! forgotten at once, so no request finds it; the data plane takes it at
//! its next wake and reports it with every state until the manager drops
//! its allocation id.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use oss_stock_wire::shard::ShardId;

use super::super::data_plane::Lost;
use super::shards::StockShards;
use super::slot::Slot;

impl StockShards {
    /// Lets go of `held`, the copy of `shard` in `slot` that failed for
    /// `reason`, and records it lost. Only that slot is forgotten: a copy
    /// opened since under the shard stays.
    pub(super) fn lose<'s>(
        &self,
        (shard, slot): (&ShardId, &'s Arc<Mutex<Slot>>),
        mut held: MutexGuard<'s, Slot>,
        reason: &str,
    ) {
        // A segment a bulk builds writes into the copy's directory: the
        // copy is shut, and may be opened again, only once it is done.
        if held.building.is_busy() {
            let building = Arc::clone(&held.building);
            drop(held);
            building.wait(false);
            held = super::shards::lock_now(slot);
        }
        // ALLOC: the copy's id and why, once a copy lost.
        let lost = Lost {
            shard: shard.clone(),
            allocation_id: held.allocation_id.clone(),
            reason: reason.to_owned(),
        };
        drop(held.shut(false));
        drop(held);
        self.forget_if(shard, slot);
        oss_obs::error!(
            "a stock copy failed and was let go",
            index = shard.index.name.as_str(),
            shard = shard.id,
            allocation_id = lost.allocation_id.as_str(),
            why = reason
        );
        let mut all = self.lost.lock().unwrap_or_else(PoisonError::into_inner);
        if !all.contains(&lost) {
            all.push(lost);
        }
    }

    /// The copies lost since last asked.
    pub(super) fn take_lost(&self) -> Vec<Lost> {
        std::mem::take(&mut *self.lost.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[cfg(test)]
#[path = "lost_tests.rs"]
mod tests;
