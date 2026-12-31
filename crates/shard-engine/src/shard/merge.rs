//! Merging a shard's small segments after a refresh, under a guard the node
//! grants and the shard holds for as long as the merge runs.

use std::sync::Arc;

use lucene_index::merge_policy::MergePolicyConfig;
use oss_doc::mapping::{Mapper, Object, Value};

use super::{Shard, message};

/// Held for as long as a merge runs; dropping it gives back the node's
/// permission and the memory reserved for the merge.
pub trait MergeGuard: Send {}

impl<T: Send> MergeGuard for T {}

/// What lets a shard merge: the node's permit and a memory reservation.
pub trait MergeGate: Send + Sync {
    /// Starts a merge that can hold `bytes` at its peak, or `None` when the
    /// node will not allow one now. It never waits: a shard refused tries at
    /// its next refresh.
    fn try_start(&self, bytes: u64) -> Option<Box<dyn MergeGuard>>;
}

/// How a shard's segments merge.
#[derive(Clone, Debug)]
pub struct MergeSettings {
    /// Segments one tier holds before a merge is due.
    pub segments_per_tier: usize,
    /// Segments one merge takes at most.
    pub max_merge_at_once: usize,
    /// The size past which a segment is not merged, and so the most one
    /// merge writes.
    pub max_merged_segment_bytes: u64,
}

/// Where a shard reads its merge settings, each time it considers a merge,
/// so a change reaches a shard already open.
pub type MergeSource = Arc<dyn Fn() -> MergeSettings + Send + Sync>;

/// A shard's merge settings and the gate it asks.
pub(super) struct Merging {
    source: MergeSource,
    gate: Arc<dyn MergeGate>,
    /// The caller takes each merge to run it without the shard
    /// ([`Shard::take_merge`]) instead of the refresh running it.
    pub(super) taken: bool,
    /// A refresh committed since the last take: a merge may be due.
    pub(super) due: bool,
    /// The gate refused the last merge due; [`Shard::retry_refused_merge`]
    /// makes it due again.
    pub(super) refused: bool,
}

/// How a merge is admitted: a guard taken for the segments the policy may
/// pick, or, for a mapping that builds native ANN structures, a guard per
/// group sized by its documents.
pub(super) enum Admission {
    Ordinary(Box<dyn MergeGuard>),
    /// Bytes each document needs to build the native structures.
    Native(u64),
}

/// Per-row allowance for the default disk graph. The in-memory neighbour
/// and score arrays coexist with renumbered adjacency and the outgoing
/// records. Include the graph's upper levels, growable buffers and
/// per-row bookkeeping in addition to level-zero edges.
pub(super) const DISK_GRAPH_BYTES_PER_DOC: u64 = 768;

/// Estimated decoded construction bytes per document across mapped native
/// fields. Include the gathered float rows and their work copies, plus
/// routing tables or graph adjacency and ordinal state.
pub(super) fn native_bytes_per_doc(object: &Object) -> u64 {
    object
        .children()
        .iter()
        .map(|(_, mapper)| match mapper {
            Mapper::Object(child) => native_bytes_per_doc(child),
            Mapper::Leaf(leaf) => {
                let Some(Value::Method(method)) = leaf.get("method") else {
                    return 0;
                };
                if method.engine.as_deref() != Some("extended") {
                    return 0;
                }
                let structural: u64 = match method.name.as_str() {
                    "ivf" => 256,
                    "disk_hnsw" => DISK_GRAPH_BYTES_PER_DOC,
                    _ => return 0,
                };
                let dim = match leaf.get("dimension") {
                    Some(Value::Int(dim)) => u64::try_from(*dim).unwrap_or(0),
                    _ => 0,
                };
                structural.saturating_add(dim.saturating_mul(16))
            }
        })
        .fold(0, u64::saturating_add)
}

impl<'d> Shard<'d> {
    /// Merges this shard's small segments after each refresh, when `gate`
    /// allows it.
    #[must_use]
    pub fn with_merging(self, settings: MergeSettings, gate: Arc<dyn MergeGate>) -> Self {
        self.with_merging_from(Arc::new(move || settings.clone()), gate)
    }

    /// Merges this shard's small segments after each refresh, when `gate`
    /// allows it, under the settings `source` gives at that refresh.
    #[must_use]
    pub fn with_merging_from(mut self, source: MergeSource, gate: Arc<dyn MergeGate>) -> Self {
        self.merging = Some(Merging {
            source,
            gate,
            taken: false,
            due: false,
            refused: false,
        });
        self
    }

    /// Leaves merges to the caller, which takes each after a refresh
    /// ([`Self::take_merge`]) and runs it without the shard; a refresh no
    /// longer merges. No-op without merging.
    #[must_use]
    pub fn taking_merges(mut self) -> Self {
        if let Some(merging) = &mut self.merging {
            merging.taken = true;
        }
        self
    }

    /// Merges small segments when a tier is full and the gate allows it, and
    /// reports whether a merge ran. The writer is opened with no merge
    /// policy, so `commit` never merges; the policy is installed only while
    /// the guard is held, and a merge changes the writer's view alone: the
    /// caller commits again to make it durable.
    pub(super) fn merge_small_segments(&mut self) -> Result<bool, String> {
        if let Some(merging) = &mut self.merging
            && merging.taken
        {
            merging.due = true;
            return Ok(false);
        }
        let before = self.writer.segment_infos().segments.len();
        let Some((config, admission)) = self.merge_admission()? else {
            return Ok(false);
        };
        let Some(merging) = &self.merging else {
            return Ok(false);
        };
        self.writer.set_merge_policy(Some(config));
        let (merged, ordinary_guard) = match admission {
            Admission::Ordinary(guard) => (
                oss_doc::substring_reserve::writing(|| self.writer.maybe_merge()),
                Some(guard),
            ),
            // The selected group's physical size includes inputs whose
            // delete-adjusted size is small. A graph can also be built when
            // the selected inputs were too small to have graphs of their own.
            Admission::Native(native) => (
                oss_doc::substring_reserve::writing(|| {
                    self.writer.maybe_merge_with_admission(|bytes, max_docs| {
                        merging.gate.try_start(native_peak(native, bytes, max_docs))
                    })
                }),
                None,
            ),
        };
        self.writer.set_merge_policy(None);
        drop(ordinary_guard);
        merged.map_err(|e| message(&e))?;
        Ok(self.writer.segment_infos().segments.len() < before)
    }

    /// The policy a merge is picked by and how it is admitted, when a tier
    /// is full and, for an ordinary mapping, the gate allows it; `None`
    /// otherwise, noting a gate that refused.
    pub(super) fn merge_admission(
        &mut self,
    ) -> Result<Option<(MergePolicyConfig, Admission)>, String> {
        let Some(merging) = &self.merging else {
            return Ok(None);
        };
        let settings = (merging.source)();
        if self.writer.segment_infos().segments.len() <= settings.segments_per_tier {
            return Ok(None);
        }
        let native = native_bytes_per_doc(self.mapping.root());
        let admission = if native == 0 {
            let (mergeable, held) = self.mergeable(settings.max_merged_segment_bytes / 2)?;
            if mergeable <= settings.segments_per_tier {
                return Ok(None);
            }
            let peak = held
                .min(settings.max_merged_segment_bytes)
                .saturating_mul(2);
            let Some(guard) = merging.gate.try_start(peak) else {
                self.note_refused();
                return Ok(None);
            };
            Admission::Ordinary(guard)
        } else {
            Admission::Native(native)
        };
        #[allow(clippy::cast_precision_loss)]
        let config = MergePolicyConfig {
            segments_per_tier: settings.segments_per_tier as f64,
            max_merge_at_once: settings.max_merge_at_once,
            max_merged_segment_size: settings.max_merged_segment_bytes,
            ..MergePolicyConfig::default()
        };
        Ok(Some((config, admission)))
    }

    /// Notes that the gate refused a merge the tier wants.
    pub(super) fn note_refused(&mut self) {
        if let Some(merging) = &mut self.merging {
            merging.refused = true;
        }
    }

    /// The gate this shard asks before a merge.
    pub(super) fn merge_gate(&self) -> Option<&Arc<dyn MergeGate>> {
        self.merging.as_ref().map(|m| &m.gate)
    }

    /// How many segments are under `limit` (half the merge cap), and their
    /// bytes.
    fn mergeable(&self, limit: u64) -> Result<(usize, u64), String> {
        let (mut count, mut total) = (0usize, 0u64);
        for info in &self.writer.segment_infos().segments {
            let mut bytes = 0u64;
            for name in lucene_index::index_file_deleter::segment_files(self.dir, info)
                .map_err(|e| message(&e))?
            {
                bytes = bytes.saturating_add(self.dir.file_length(&name).map_err(|e| message(&e))?);
            }
            if bytes < limit {
                count = count.saturating_add(1);
                total = total.saturating_add(bytes);
            }
        }
        Ok((count, total))
    }
}

/// The peak bytes a merge of `bytes` over `max_docs` documents holds when
/// each document needs `native` bytes to build its native structures.
pub(super) fn native_peak(native: u64, bytes: u64, max_docs: u64) -> u64 {
    bytes
        .saturating_mul(2)
        .saturating_add(max_docs.saturating_mul(native))
}

#[cfg(test)]
mod tests {
    use super::native_bytes_per_doc;
    use oss_doc::mapping::{Mapping, ParseOptions};

    #[test]
    fn a_nested_native_mapping_reserves_codec_construction_space() {
        let mapping = |engine, method| {
            let source = r#"{"properties":{"obj":{"properties":{"v":{"type":"knn_vector","dimension":8,"method":{"engine":"ENGINE","name":"METHOD"}}}}}}"#
                .replace("ENGINE", engine)
                .replace("METHOD", method);
            Mapping::parse_with(
                source.as_bytes(),
                ParseOptions {
                    knn: Some(true),
                    ..ParseOptions::default()
                },
            )
            .unwrap()
        };
        for (engine, method, expected) in [
            ("extended", "ivf", 384),
            ("extended", "disk_hnsw", 896),
            ("lucene", "hnsw", 0),
        ] {
            assert_eq!(
                native_bytes_per_doc(mapping(engine, method).root()),
                expected
            );
        }
    }
}
