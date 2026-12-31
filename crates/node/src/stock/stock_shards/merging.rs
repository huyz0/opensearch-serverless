//! Segment merges of the stock copies held here. Each copy merges its small
//! segments after a refresh, as a hybrid writer's shard does: under the
//! node's `serverless.writer.merge.*` settings, each overridden by the
//! index's `index.merge.policy.*` within the node's bounds, read again at
//! every refresh as the applied state has them. Every merge of the member
//! asks one gate, which runs one merge at a time: the writer role's, with its
//! memory held in the node's budget, once the member serves a storage mode;
//! before that, or on a member holding only stock copies, a gate of its own
//! that reserves twice the merge cap, the cap held to an eighth of the
//! member's memory (`MemberConfig::read`). Fewer segments mean fewer
//! dictionaries for each id lookup of a bulk to seek.

use std::sync::{Arc, PoisonError, RwLock};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_writer::index::{MergeGate, MergeSettings, MergeSource};

use super::super::committed::Committed;
use super::super::placement::UUID;
use crate::writer::MergeConfig;
use crate::writer::merging::{NodeMergeGate, policy::policy, resolved};

/// The node's merge settings and the gate every stock copy asks.
type Shared = (MergeSettings, Arc<dyn MergeGate>);

/// How the stock copies of this member merge.
#[derive(Clone)]
pub(crate) struct StockMerging {
    /// The node's settings, before an index's policy, and the gate: shared
    /// by every copy, so a gate handed over later reaches the copies open.
    shared: Arc<RwLock<Shared>>,
    /// The applied state, whose index metadata holds each index's policy.
    committed: Arc<Committed>,
    /// `serverless.writer.merge.stock_off_lock`: copies run their merges
    /// without their lock.
    off_lock: bool,
}

impl StockMerging {
    /// `config`'s merging (its cap already held to the member's memory), the
    /// indices' policies read from `committed`; `None` when it is off.
    pub(crate) fn of(config: &MergeConfig, committed: &Arc<Committed>) -> Option<Self> {
        if !config.enabled {
            return None;
        }
        let cap = config.max_merged_segment_bytes;
        let bytes = usize::try_from(cap.saturating_mul(2)).unwrap_or(usize::MAX);
        let budget = BudgetConfig::new(bytes)
            .with_pool(Pool::OpenIndexes, bytes)
            .ok()?;
        // ALLOC: one gate a member, reserving at most twice the cap.
        let gate: Arc<dyn MergeGate> = Arc::new(NodeMergeGate::in_pool(
            MemoryBudget::new(&budget),
            Pool::OpenIndexes,
        ));
        let node = MergeSettings {
            segments_per_tier: config.segments_per_tier,
            max_merge_at_once: config.max_merge_at_once,
            max_merged_segment_bytes: cap,
        };
        Some(Self {
            // ALLOC: one shared entry a member.
            shared: Arc::new(RwLock::new((node, gate))),
            committed: Arc::clone(committed),
            off_lock: config.stock_off_lock,
        })
    }

    /// Whether copies run their merges without their lock.
    pub(crate) fn off_lock(&self) -> bool {
        self.off_lock
    }

    /// Merges from now on under `node`'s settings through `gate`: the
    /// writer role's, so the member runs one merge at a time in its budget.
    pub(crate) fn share(&self, (node, gate): Shared) {
        *self.shared.write().unwrap_or_else(PoisonError::into_inner) = (node, gate);
    }

    /// What a copy of `index` (uuid `uuid`) merges by: the node's settings
    /// with the index's policy as the applied state holds it at each
    /// refresh, and the gate shared at each merge.
    pub(super) fn of_index(&self, index: &str, uuid: &str) -> (MergeSource, Arc<dyn MergeGate>) {
        let (shared, committed) = (Arc::clone(&self.shared), Arc::clone(&self.committed));
        // ALLOC: the index's name and uuid, once a copy opened.
        let (index, uuid) = (index.to_owned(), uuid.to_owned());
        let settings_shared = Arc::clone(&shared);
        // ALLOC: one settings source a copy opened.
        let source: MergeSource = Arc::new(move || {
            let node = settings_shared
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .0
                .clone();
            let index_policy = committed
                .get()
                .and_then(|state| {
                    let metadata = state.metadata.indices.get(index.as_str())?;
                    let same = metadata.settings.get(UUID).map(AsRef::<str>::as_ref)
                        == Some(uuid.as_str());
                    same.then(|| {
                        policy(|key| {
                            metadata
                                .settings
                                .get(key)
                                .map(|v| AsRef::<str>::as_ref(v).to_owned())
                        })
                    })
                })
                .unwrap_or_default();
            resolved(&node, index_policy)
        });
        // ALLOC: one gate handle a copy opened.
        let gate: Arc<dyn MergeGate> = Arc::new(SharedGate(shared));
        (source, gate)
    }
}

/// The gate shared at the time of each merge.
struct SharedGate(Arc<RwLock<Shared>>);

impl MergeGate for SharedGate {
    fn try_start(&self, bytes: u64) -> Option<Box<dyn oss_writer::index::MergeGuard>> {
        let gate = Arc::clone(&self.0.read().unwrap_or_else(PoisonError::into_inner).1);
        gate.try_start(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::data_plane::INDEX;
    use super::super::search::tests::state;
    use super::*;

    const MAPPING: &str = r#"{"_doc":{"properties":{"n":{"type":"long"}}}}"#;

    fn on() -> MergeConfig {
        MergeConfig {
            enabled: true,
            ..MergeConfig::off()
        }
    }

    /// A member applying a state whose index sets `index`'s policy, and the
    /// merging of its copies, with the index's uuid.
    fn applied(index: &[(&str, &str)]) -> (Arc<Committed>, StockMerging, String) {
        let committed = Arc::new(Committed::default());
        let state = state(MAPPING, index);
        let uuid = state
            .metadata
            .indices
            .get(INDEX)
            .unwrap()
            .settings
            .get(UUID)
            .unwrap()
            .to_owned();
        committed.applied(Arc::new(state));
        let merging = StockMerging::of(&on(), &committed).expect("on");
        (committed, merging, uuid)
    }

    fn triple(s: &MergeSettings) -> (usize, usize, u64) {
        (
            s.segments_per_tier,
            s.max_merge_at_once,
            s.max_merged_segment_bytes,
        )
    }

    #[test]
    fn no_merging_when_the_node_turns_it_off() {
        let committed = Arc::new(Committed::default());
        assert!(StockMerging::of(&MergeConfig::off(), &committed).is_none());
    }

    #[test]
    fn a_copy_merges_by_the_node_settings_unless_its_index_policy_sets_them_now() {
        let (committed, merging, uuid) = applied(&[]);
        let (source, _) = merging.of_index(INDEX, &uuid);
        assert_eq!(triple(&source()), (8, 10, 64 << 20));
        // A policy update reaches the copy open at its next merge; a cap
        // above the node's merges at the node's.
        let state = state(
            MAPPING,
            &[
                ("index.merge.policy.segments_per_tier", "4"),
                ("index.merge.policy.max_merge_at_once", "5"),
                ("index.merge.policy.max_merged_segment", "5gb"),
            ],
        );
        let same = state
            .metadata
            .indices
            .get(INDEX)
            .unwrap()
            .settings
            .get(UUID)
            .unwrap()
            .to_owned();
        assert_eq!(same, uuid, "the same index");
        committed.applied(Arc::new(state));
        assert_eq!(triple(&source()), (4, 5, 64 << 20));
        // Another index of the same name: the node's settings.
        let (other, _) = merging.of_index(INDEX, "another-uuid");
        assert_eq!(triple(&other()), (8, 10, 64 << 20));
    }

    #[test]
    fn one_merge_at_a_time_within_twice_the_cap_until_a_gate_is_shared() {
        let (_committed, merging, uuid) = applied(&[]);
        let (source, gate) = merging.of_index(INDEX, &uuid);
        assert!(gate.try_start(256 << 20).is_none(), "past twice the cap");
        let held = gate.try_start(128 << 20).expect("one merge");
        assert!(gate.try_start(1).is_none(), "a second waits");
        drop(held);
        // The writer role's gate, shared later, serves the copies open.
        let writer: Arc<dyn MergeGate> = Arc::new(NodeMergeGate::in_pool(
            MemoryBudget::new(
                &BudgetConfig::new(1 << 30)
                    .with_pool(Pool::OpenIndexes, 1 << 30)
                    .unwrap(),
            ),
            Pool::OpenIndexes,
        ));
        let node = MergeSettings {
            segments_per_tier: 3,
            max_merge_at_once: 3,
            max_merged_segment_bytes: 512 << 20,
        };
        merging.share((node, writer));
        assert!(gate.try_start(256 << 20).is_some(), "the writer's pool");
        assert_eq!(triple(&source()), (3, 3, 512 << 20));
    }

    /// The copies a member opens merge: a primary refreshed after each of
    /// many writes keeps about a tier of segments, and one that does not
    /// merge keeps them all.
    #[test]
    fn a_copy_the_member_opens_merges_its_segments() {
        use super::super::search::tests::{member_with, write};
        use super::super::shards::lock;
        let segments = |merges: bool| {
            let member = member_with("stock-merging", state(MAPPING, &[]), |committed| {
                merges.then(|| StockMerging::of(&on(), committed)).flatten()
            });
            for i in 0..24 {
                let id = format!("d{i}");
                write(&member, &[(id.as_str(), i, "t")]);
                let slot = member.stock.slot(&member.shard).expect("held");
                lock(&slot).with(|s| s.refresh().expect("refresh"));
            }
            let slot = member.stock.slot(&member.shard).expect("held");
            // The merges run on threads of their own: the last one's
            // segment is committed by the refresh after it publishes.
            for _ in 0..2_000 {
                if !lock(&slot).merges.running() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(!lock(&slot).merges.running(), "the merge did not end");
            lock(&slot).engine(|s| s.refresh().expect("refresh"));
            let count = lock(&slot).engine(|s| {
                s.shard()
                    .last_reader()
                    .map_or(0, |r| r.segment_readers().len())
            });
            count.expect("open")
        };
        assert_eq!(segments(false), 24);
        let merged = segments(true);
        assert!(merged <= 16, "{merged} segments with merging");
    }
}
