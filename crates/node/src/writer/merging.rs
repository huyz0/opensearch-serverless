//! A shard's segment merging on this node: the setting that turns it on and
//! the gate each shard asks before it merges.

pub(crate) mod policy;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_types::settings::{BoolSetting, Kind, LongSetting, Scope, Setting};
use oss_writer::bulk::IndexMergePolicy;
use oss_writer::index::{MergeGate, MergeGuard, MergeSettings, MergeSource};

use super::WriterRole;

/// `serverless.writer.merge.enabled`: whether a shard merges its small segments after a refresh.
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.writer.merge.enabled",
    true,
    Scope::Node,
    "Whether a shard this node writes merges its small segments after a refresh, so a commit lists \
     a bounded number of segments. On by default: it makes no request, and a cold open and a refresh get cheaper (ADR 0059).",
);

/// `serverless.writer.merge.segments_per_tier`.
pub const SEGMENTS_PER_TIER: LongSetting = LongSetting::new(
    "serverless.writer.merge.segments_per_tier",
    8,
    2,
    64,
    Scope::Node,
    "How many segments one tier of a shard holds before a merge is due.",
);

/// `serverless.writer.merge.max_merge_at_once`.
pub const MAX_MERGE_AT_ONCE: LongSetting = LongSetting::new(
    "serverless.writer.merge.max_merge_at_once",
    10,
    2,
    64,
    Scope::Node,
    "How many segments one merge takes at most.",
);

/// `serverless.writer.merge.max_merged_segment_mb`.
pub const MAX_MERGED_SEGMENT_MB: LongSetting = LongSetting::new(
    "serverless.writer.merge.max_merged_segment_mb",
    64,
    1,
    1024,
    Scope::Node,
    "The size in MiB past which a segment is not merged again, and so the most one merge writes; \
     a merge reserves twice this from the open-indexes pool at most (the writer-shards pool on a \
     stock member, which holds the cap to a quarter of that pool).",
);

/// `serverless.writer.merge.stock_off_lock`.
pub const STOCK_OFF_LOCK: BoolSetting = BoolSetting::new(
    "serverless.writer.merge.stock_off_lock",
    false,
    Scope::Node,
    "Whether a stock shard copy this node holds runs its merges on a thread of their own without \
     the copy's lock, committed by the copy's next write, instead of inside its refresh. Off by \
     default: measured faster indexing and a lower worst-case search latency, but a higher \
     search p99 while the copy indexes (docs/specs/stock-copy-merges).",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ENABLED.setting(),
    STOCK_OFF_LOCK.setting(),
    SEGMENTS_PER_TIER.setting(),
    MAX_MERGE_AT_ONCE.setting(),
    MAX_MERGED_SEGMENT_MB.setting(),
];

/// The `serverless.writer.merge.*` settings of this node, read from the
/// cluster register at start: the boot lookup answers the old
/// `OSS_WRITER_MERGE*` names from the register or the defaults, never from
/// the environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeConfig {
    /// Whether shards merge their small segments; on by default.
    pub enabled: bool,
    /// Segments one tier holds before a merge is due.
    pub segments_per_tier: usize,
    /// Segments one merge takes at most.
    pub max_merge_at_once: usize,
    /// The size past which a segment is not merged, in bytes.
    pub max_merged_segment_bytes: u64,
    /// Whether stock copies run their merges without their lock.
    pub stock_off_lock: bool,
}

impl MergeConfig {
    /// Merging off, every bound at its default.
    pub fn off() -> Self {
        Self {
            enabled: false,
            segments_per_tier: 8,
            max_merge_at_once: 10,
            max_merged_segment_bytes: 64 << 20,
            stock_off_lock: false,
        }
    }

    /// Reads the settings from `get`, each bounded.
    ///
    /// # Errors
    ///
    /// A value that is not a number or not true or false, or is out of its bounds.
    pub fn read(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, String> {
        let text = |key: &str, default: &str| {
            get(key)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| default.to_owned())
        };
        let number = |key: &str, default: &str, low: u64, high: u64| -> Result<u64, String> {
            let value: u64 = text(key, default)
                .parse()
                .map_err(|e| format!("{key}: {e}"))?;
            if (low..=high).contains(&value) {
                Ok(value)
            } else {
                Err(format!("{key} [{value}] is outside {low}..={high}"))
            }
        };
        let enabled = match text("OSS_WRITER_MERGE", "true").as_str() {
            "true" => true,
            "false" => false,
            other => return Err(format!("OSS_WRITER_MERGE is [{other}], not true or false")),
        };
        Ok(Self {
            enabled,
            segments_per_tier: usize::try_from(number(
                "OSS_WRITER_MERGE_SEGMENTS_PER_TIER",
                "8",
                2,
                64,
            )?)
            .unwrap_or(8),
            max_merge_at_once: usize::try_from(number("OSS_WRITER_MERGE_AT_ONCE", "10", 2, 64)?)
                .unwrap_or(10),
            max_merged_segment_bytes: number("OSS_WRITER_MERGE_MAX_SEGMENT_MB", "64", 1, 1024)?
                << 20,
            stock_off_lock: match text(STOCK_OFF_LOCK.setting().key, "false").as_str() {
                "true" => true,
                "false" => false,
                other => {
                    return Err(format!(
                        "{} is [{other}], not true or false",
                        STOCK_OFF_LOCK.setting().key
                    ));
                }
            },
        })
    }
}

/// What a node grants a shard that asks to merge: one merge at a time, and
/// the bytes reserved from the open-indexes pool, or held for merges
/// already.
pub(crate) struct NodeMergeGate {
    budget: MemoryBudget,
    pool: Pool,
    /// On a role that reserves its shards (ADR 0219): the bytes kept in
    /// `writer_shards` for one merge, held from the start, so a merge never
    /// competes with the shards' growth for them.
    standing: Option<Reservation>,
    busy: Arc<AtomicBool>,
    skipped_for_permit: AtomicU64,
    skipped_for_memory: AtomicU64,
    started: AtomicU64,
}

/// Held while a merge runs; gives the permit and the bytes back.
struct Held {
    busy: Arc<AtomicBool>,
    reserved: Option<Reservation>,
}

impl Drop for Held {
    fn drop(&mut self) {
        // The bytes go back before the permit, so the next shard that gets
        // the permit finds them free.
        drop(self.reserved.take());
        self.busy.store(false, Ordering::Release);
    }
}

impl NodeMergeGate {
    /// A gate whose merges reserve from `pool` of `budget`.
    pub(crate) fn in_pool(budget: MemoryBudget, pool: Pool) -> Self {
        Self {
            budget,
            pool,
            standing: None,
            busy: Arc::new(AtomicBool::new(false)),
            skipped_for_permit: AtomicU64::new(0),
            skipped_for_memory: AtomicU64::new(0),
            started: AtomicU64::new(0),
        }
    }

    /// A gate whose merges run inside `standing`, held for them already:
    /// one larger than it reserves the rest from the pool.
    pub(crate) fn holding(budget: MemoryBudget, standing: Reservation) -> Self {
        let pool = standing.pool();
        Self {
            standing: Some(standing),
            ..Self::in_pool(budget, pool)
        }
    }

    /// How many merges were skipped because another shard was merging, and
    /// because the pool could not hold the merge.
    pub(crate) fn skipped(&self) -> (u64, u64) {
        (
            self.skipped_for_permit.load(Ordering::Relaxed),
            self.skipped_for_memory.load(Ordering::Relaxed),
        )
    }
}

impl MergeGate for NodeMergeGate {
    fn try_start(&self, bytes: u64) -> Option<Box<dyn MergeGuard>> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            self.skipped_for_permit.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let wanted = usize::try_from(bytes).unwrap_or(usize::MAX);
        let reserved = match &self.standing {
            Some(held) if wanted <= held.bytes() => Ok(None),
            // Larger than what is held (an index whose merge also builds a
            // native vector graph): the rest from the pool, when it has room.
            Some(held) => self
                .budget
                .try_reserve(self.pool, wanted.saturating_sub(held.bytes()))
                .map(Some)
                .map_err(|_| ()),
            None => self
                .budget
                .try_reserve(self.pool, wanted)
                .map(Some)
                .map_err(|_| ()),
        };
        match reserved {
            // ALLOC: one guard a merge.
            Ok(reserved) => {
                self.started.fetch_add(1, Ordering::Relaxed);
                Some(Box::new(Held {
                    busy: Arc::clone(&self.busy),
                    reserved,
                }))
            }
            Err(_) => {
                self.busy.store(false, Ordering::Release);
                self.skipped_for_memory.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
}

impl WriterRole {
    /// Makes the shards this role opens from now on merge their small
    /// segments under `config`, drawing their memory from `budget`. Nothing
    /// changes when `config` is off.
    pub fn set_merging(&self, config: &MergeConfig, budget: &MemoryBudget) {
        self.set_merging_with(
            config,
            NodeMergeGate::in_pool(budget.clone(), Pool::OpenIndexes),
        );
    }

    /// As [`Self::set_merging`], with merges running inside `standing`.
    pub(crate) fn set_merging_holding(
        &self,
        config: &MergeConfig,
        budget: &MemoryBudget,
        standing: Reservation,
    ) {
        self.set_merging_with(config, NodeMergeGate::holding(budget.clone(), standing));
    }

    fn set_merging_with(&self, config: &MergeConfig, gate: NodeMergeGate) {
        if !config.enabled {
            return;
        }
        let settings = MergeSettings {
            segments_per_tier: config.segments_per_tier,
            max_merge_at_once: config.max_merge_at_once,
            max_merged_segment_bytes: config.max_merged_segment_bytes,
        };
        // ALLOC: one gate a node.
        let gate = Arc::new(gate);
        // A second call keeps the first.
        let _ = self.merging.set((settings, gate));
    }
}

/// The settings a shard merges under: the node's, with each value the
/// index's policy sets in its place, held to the node settings' bounds; a
/// `max_merged_segment` is also held to the node's configured cap (a stock
/// 5gb merges at the node's cap; a merge reserves twice its cap).
pub(crate) fn resolved(node: &MergeSettings, index: IndexMergePolicy) -> MergeSettings {
    let bound = |value: Option<u64>, setting: &LongSetting, node: usize| {
        value.map_or(node, |v| {
            let (low, high) = bounds(setting);
            usize::try_from(v.clamp(low, high)).unwrap_or(node)
        })
    };
    let (low_mb, high_mb) = bounds(&MAX_MERGED_SEGMENT_MB);
    MergeSettings {
        segments_per_tier: bound(
            index.segments_per_tier,
            &SEGMENTS_PER_TIER,
            node.segments_per_tier,
        ),
        max_merge_at_once: bound(
            index.max_merge_at_once,
            &MAX_MERGE_AT_ONCE,
            node.max_merge_at_once,
        ),
        // At most the node's own cap, never above it: a merge reserves twice
        // its cap from the node's pool, which the operator sized for the node
        // setting; an index may only lower it.
        max_merged_segment_bytes: index.max_merged_segment_bytes.map_or(
            node.max_merged_segment_bytes,
            |b| {
                b.clamp(
                    low_mb.saturating_mul(1 << 20),
                    high_mb.saturating_mul(1 << 20),
                )
                .min(node.max_merged_segment_bytes)
            },
        ),
    }
}

/// A whole-number setting's bounds, as unsigned values.
fn bounds(setting: &LongSetting) -> (u64, u64) {
    match setting.setting().kind {
        Kind::Long { min, max, .. } => (
            u64::try_from(min).unwrap_or(0),
            u64::try_from(max).unwrap_or(u64::MAX),
        ),
        _ => (0, u64::MAX),
    }
}

impl WriterRole {
    /// What a shard of the index `name` (uuid `uuid`) opened now merges
    /// with, when merging is on: the node's settings, overridden by the
    /// index's merge policy as the role's index cache holds it at each
    /// refresh, so an update reaches the shard at its next merge.
    pub(super) fn merging_for_open(
        &self,
        name: &str,
        uuid: &str,
    ) -> Option<(MergeSource, Arc<dyn MergeGate>)> {
        let (settings, gate) = self.merging.get()?;
        let gate: Arc<dyn MergeGate> = Arc::clone(gate) as Arc<dyn MergeGate>;
        let node = settings.clone();
        let routes = Arc::clone(&self.routes);
        // ALLOC: the index's name and uuid, once a shard opened.
        let (name, uuid) = (name.to_owned(), uuid.to_owned());
        let source: MergeSource = Arc::new(move || {
            // ALLOC: one cached index entry cloned a refresh.
            let policy = routes
                .cached(&name)
                .filter(|index| index.uuid == uuid)
                .map(|index| index.merge)
                .unwrap_or_default();
            resolved(&node, policy)
        });
        Some((source, gate))
    }

    /// The node's merge settings and gate, when merging is on: what a stock
    /// copy on this node merges through too.
    pub(crate) fn merging_shared(&self) -> Option<(MergeSettings, Arc<dyn MergeGate>)> {
        let (settings, gate) = self.merging.get()?;
        Some((settings.clone(), Arc::clone(gate) as Arc<dyn MergeGate>))
    }

    /// How many merges this node's shards started.
    pub fn merges_started(&self) -> u64 {
        self.merging
            .get()
            .map_or(0, |(_, gate)| gate.started.load(Ordering::Relaxed))
    }

    /// How many merges were skipped because another shard of this node was
    /// merging, and because the memory pool could not hold the merge.
    pub fn merges_skipped(&self) -> (u64, u64) {
        self.merging
            .get()
            .map_or((0, 0), |(_, gate)| gate.skipped())
    }
}

#[cfg(test)]
#[path = "merging_tests.rs"]
mod tests;
