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
        self.merging = Some(Merging { source, gate });
        self
    }

    /// Merges small segments when a tier is full and the gate allows it, and
    /// reports whether a merge ran. The writer is opened with no merge
    /// policy, so `commit` never merges; the policy is installed only while
    /// the guard is held, and a merge changes the writer's view alone: the
    /// caller commits again to make it durable.
    pub(super) fn merge_small_segments(&mut self) -> Result<bool, String> {
        let Some(merging) = &self.merging else {
            return Ok(false);
        };
        let settings = (merging.source)();
        let before = self.writer.segment_infos().segments.len();
        if before <= settings.segments_per_tier {
            return Ok(false);
        }
        let native = native_bytes_per_doc(self.mapping.root());
        let ordinary_guard = if native == 0 {
            let (mergeable, held) = self.mergeable(settings.max_merged_segment_bytes / 2)?;
            if mergeable <= settings.segments_per_tier {
                return Ok(false);
            }
            let peak = held
                .min(settings.max_merged_segment_bytes)
                .saturating_mul(2);
            let Some(guard) = merging.gate.try_start(peak) else {
                return Ok(false);
            };
            Some(guard)
        } else {
            None
        };
        #[allow(clippy::cast_precision_loss)]
        let config = MergePolicyConfig {
            segments_per_tier: settings.segments_per_tier as f64,
            max_merge_at_once: settings.max_merge_at_once,
            max_merged_segment_size: settings.max_merged_segment_bytes,
            ..MergePolicyConfig::default()
        };
        self.writer.set_merge_policy(Some(config));
        let merged = oss_doc::substring_reserve::writing(|| {
            if native == 0 {
                self.writer.maybe_merge()
            } else {
                // The selected group's physical size includes inputs whose
                // delete-adjusted size is small. A graph can also be built when
                // the selected inputs were too small to have graphs of their own.
                self.writer.maybe_merge_with_admission(|bytes, max_docs| {
                    let peak = bytes
                        .saturating_mul(2)
                        .saturating_add(max_docs.saturating_mul(native));
                    merging.gate.try_start(peak)
                })
            }
        });
        self.writer.set_merge_policy(None);
        drop(ordinary_guard);
        merged.map_err(|e| message(&e))?;
        Ok(self.writer.segment_infos().segments.len() < before)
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
