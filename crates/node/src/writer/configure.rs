//! What the node's configuration sets on the writer role.

use std::sync::Arc;

use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_writer::index::{FlushCredit, FlushGate};

use super::{ShardCap, WriterRole};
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
    /// reserve (ADR 0219). A role that reserves its shards keeps two merges'
    /// output free in that pool, its merge cap held to a quarter of it so
    /// the headroom is at most half; one that counts keeps merges in
    /// `open_indexes`.
    fn configure_shard_memory(&self, config: &Config, budget: &MemoryBudget) {
        if !config.reserve_shards {
            self.set_merging(&config.merge, budget);
            self.set_shard_memory(budget, false, 0);
            return;
        }
        let quarter = u64::try_from(budget.limit(Pool::WriterShards) / 4).unwrap_or(u64::MAX);
        let mut merge = config.merge.clone();
        merge.max_merged_segment_bytes = merge.max_merged_segment_bytes.min(quarter);
        let headroom = if merge.enabled {
            usize::try_from(merge.max_merged_segment_bytes.saturating_mul(2)).unwrap_or(usize::MAX)
        } else {
            0
        };
        self.set_merging_in(&merge, budget, Pool::WriterShards);
        self.set_shard_memory(budget, true, headroom);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_mem::BudgetConfig;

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
