//! What the node's configuration sets on the writer role.

use std::sync::Arc;

use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_writer::index::{FlushCredit, FlushGate};

use super::{MergeConfig, ShardCap, WriterRole};
use crate::assemble::Config;

struct WriteBufferGate(MemoryBudget);
struct WriteBufferCredit(Reservation);

impl FlushCredit for WriteBufferCredit {
    fn try_grow(&mut self, extra: u64) -> bool {
        usize::try_from(extra).is_ok_and(|bytes| self.0.try_grow(bytes).is_ok())
    }
}

impl FlushGate for WriteBufferGate {
    fn limit(&self) -> u64 {
        u64::try_from(self.0.limit(Pool::WriteBuffers)).unwrap_or(u64::MAX)
    }

    fn block_limit(&self) -> u64 {
        let minimum =
            (crate::boot::MIN_MEMORY_BYTES / 100).saturating_mul(crate::boot::WRITE_BUFFER_PERCENT);
        self.limit().min(u64::try_from(minimum).unwrap_or(u64::MAX))
    }

    fn reserve(&self, bytes: u64) -> Option<Box<dyn FlushCredit>> {
        let bytes = usize::try_from(bytes).ok()?;
        let hold = self.0.try_reserve(Pool::WriteBuffers, bytes).ok()?;
        // ALLOC: one guard per pending batch, after its pool charge.
        Some(Box::new(WriteBufferCredit(hold)))
    }
}

impl WriterRole {
    /// Applies the write limit, hand-off, shard cap and merging settings of
    /// `config`.
    pub(crate) fn configure(&mut self, config: &Config, budget: &MemoryBudget) {
        self.set_write_limiter(config.write_limit.build());
        self.set_hand_off(config.hand_off);
        self.set_hand_back(config.hand_back);
        self.set_evict_headroom_percent(config.evict_headroom_percent);
        self.set_pinned_indexes(config.pinned_indexes.iter().cloned());
        self.set_shard_cap(ShardCap {
            max: config.max_shards,
            evict_after_millis: config.evict_after_millis,
        });
        self.configure_shard_memory(config, budget);
        // ALLOC: one shared reservation gate, once per writer node.
        self.native_flush = Some(Arc::new(WriteBufferGate(budget.clone())));
        self.set_standby_budget(budget);
        if let Some(fleet) = &config.fleet {
            let _ = self.with_ebs_fleet(Arc::clone(fleet));
        }
    }
}

impl WriterRole {
    /// Charges open shards to the `writer_shards` pool and sets where merges
    /// reserve (ADR 0219). A role that reserves its shards holds one merge's
    /// bytes (twice its cap, the cap held to a quarter of the pool) in that
    /// pool from the start and hands them to the merge gate, so shards that
    /// fill the pool never stop a merge; one that counts keeps merges in
    /// `open_indexes`.
    fn configure_shard_memory(&self, config: &Config, budget: &MemoryBudget) {
        if !config.reserve_shards {
            self.set_merging(&config.merge, budget);
            self.set_shard_memory(budget, false, 0);
            return;
        }
        let (merge, held) = member_merging(&config.merge, budget.limit(Pool::WriterShards));
        // At most half of a pool nothing has drawn on yet: taken whole.
        let mut standing = budget.empty(Pool::WriterShards);
        standing.charge_past_limit(held);
        self.set_shard_memory(budget, true, held);
        self.set_merging_holding(&merge, budget, standing);
    }
}

/// The merging of a role that reserves its shards in a `writer_shards`
/// pool of `pool` bytes, and what it holds for one merge: twice the cap,
/// the cap held to a quarter of the pool; nothing when merging is off.
fn member_merging(merge: &MergeConfig, pool: usize) -> (MergeConfig, usize) {
    let quarter = u64::try_from(pool / 4).unwrap_or(u64::MAX);
    let mut merge = merge.clone();
    merge.max_merged_segment_bytes = merge.max_merged_segment_bytes.min(quarter);
    let held = if merge.enabled {
        usize::try_from(merge.max_merged_segment_bytes.saturating_mul(2)).unwrap_or(usize::MAX)
    } else {
        0
    };
    (merge, held)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_mem::BudgetConfig;

    #[test]
    fn a_member_holds_twice_a_cap_held_to_a_quarter_of_its_pool_for_merges() {
        let on = MergeConfig {
            enabled: true,
            max_merged_segment_bytes: 64 << 20,
            ..MergeConfig::off()
        };
        let (merge, held) = member_merging(&on, 100 << 20);
        assert_eq!(merge.max_merged_segment_bytes, 25 << 20);
        assert_eq!(held, 50 << 20, "at most half the pool");
        let (merge, held) = member_merging(&on, 1 << 30);
        assert_eq!(
            (merge.max_merged_segment_bytes, held),
            (64 << 20, 128 << 20)
        );
        let off = MergeConfig {
            enabled: false,
            ..on
        };
        assert_eq!(
            member_merging(&off, 1 << 30).1,
            0,
            "no merges, nothing held"
        );
    }

    #[test]
    fn native_batch_credits_share_the_pool_and_use_a_portable_block_limit() {
        let budget = MemoryBudget::new(
            &BudgetConfig::new(1 << 30)
                .with_pool(Pool::WriteBuffers, 150 << 20)
                .unwrap(),
        );
        let gate = WriteBufferGate(budget.clone());
        assert!(
            gate.block_limit() < gate.limit(),
            "the block ceiling must fit a writer at the minimum memory setting"
        );
        let mut first = gate.reserve(96 << 20).unwrap();
        assert_eq!(budget.in_use(Pool::WriteBuffers), 96 << 20);
        assert!(gate.reserve(64 << 20).is_none());
        assert!(!first.try_grow(64 << 20));
        assert!(first.try_grow(32 << 20));
        assert_eq!(budget.in_use(Pool::WriteBuffers), 128 << 20);
        drop(first);
        assert_eq!(budget.in_use(Pool::WriteBuffers), 0);
        assert!(gate.reserve(64 << 20).is_some());
    }
}
