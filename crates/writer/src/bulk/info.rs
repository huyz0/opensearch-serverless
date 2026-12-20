//! What the writer knows of an index a bulk names, and how it routes.

use std::sync::Arc;

use oss_cluster::routing::{DocumentRouting, IndexRouting, RoutingError, UnitLayout};

use super::block::WriteBlock;

/// What the writer knows of an index a bulk names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexInfo {
    /// Its name.
    pub name: String,
    /// `index.uuid`.
    pub uuid: String,
    /// `index.number_of_shards`.
    pub shards: u32,
    /// The unit layout of an index created with a shard mode, which routes
    /// it instead of core's function.
    pub layout: Option<Arc<UnitLayout>>,
    /// `index.routing_partition_size`, 1 when unset.
    pub partition_size: u32,
    /// `index.number_of_routing_shards`, the shard count when unset.
    pub routing_shards: u32,
    /// Whether its mapping sets `_routing.required`.
    pub routing_required: bool,
    /// `index.default_pipeline`: runs when a write names none.
    pub default_pipeline: Option<String>,
    /// `index.final_pipeline`: runs after the first, whatever the write named.
    pub final_pipeline: Option<String>,
    /// The write block its settings name.
    pub write_block: WriteBlock,
    /// Whether its settings set `index.blocks.read`.
    pub read_block: bool,
    /// `index.serverless.split.max_unit_bytes`, when the index sets it: the
    /// published bytes past which a unit of it splits.
    pub split_max_bytes: Option<u64>,
    /// `index.serverless.copies.min`, when the index sets it: the copies its
    /// commits need before they publish, in EBS mode.
    pub min_copies: Option<usize>,
    /// `index.serverless.copies.spare`, when the index sets it: the warm
    /// spares its commits ask besides the copies they need.
    pub spare: Option<usize>,
    /// `index.serverless.copies.publish_gate`, when the index sets it (an
    /// index in the `ebs` storage mode always enforces): how its writer's
    /// copy gate treats its commits in place of the cluster's mode.
    pub copy_gate: Option<IndexGate>,
    /// Whether its writes go to the node's quorum write log, never to the S3
    /// log: `index.serverless.storage.mode` names anything but `hybrid` (an
    /// unreadable value counts; docs/specs/ebs-quorum-writer), or
    /// `index.serverless.write_log` is `quorum` (docs/specs/hybrid-quorum-log).
    pub ebs: bool,
    /// Whether its segments are on node disks: the `ebs` storage mode (its
    /// descriptor's format or `index.serverless.storage.mode` off `hybrid`),
    /// whose writer keeps its own copy of each commit (docs/specs/ebs-accept).
    pub on_disks: bool,
    /// Its own merge policy (`index.merge.policy.*`), each value in place of
    /// the node's when set.
    pub merge: IndexMergePolicy,
}

/// One index's own merge policy, read from `index.merge.policy.*`: each
/// value set takes the place of the node's `serverless.writer.merge.*`, as
/// the node bounds it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IndexMergePolicy {
    /// `index.merge.policy.segments_per_tier`, a fraction rounded down.
    pub segments_per_tier: Option<u64>,
    /// `index.merge.policy.max_merge_at_once`.
    pub max_merge_at_once: Option<u64>,
    /// `index.merge.policy.max_merged_segment`, in bytes.
    pub max_merged_segment_bytes: Option<u64>,
}

/// How one index's commits are gated on copies, in place of the cluster's
/// `serverless.copies.publish_gate` (docs/specs/ebs-opt-in).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexGate {
    /// Published without asking holders.
    Off,
    /// Holders asked and answers counted; published whatever they answer.
    Observe,
    /// Published only with enough copies.
    Enforce,
}

impl IndexInfo {
    /// The heap bytes its texts hold. A unit layout is not counted: it is
    /// shared with the descriptor cache the lookup came from.
    #[must_use]
    pub fn held_bytes(&self) -> usize {
        let pipeline = |p: &Option<String>| p.as_ref().map_or(0, String::capacity);
        self.name
            .capacity()
            .saturating_add(self.uuid.capacity())
            .saturating_add(pipeline(&self.default_pipeline))
            .saturating_add(pipeline(&self.final_pipeline))
    }

    /// How the index routes documents: its unit layout when it has one,
    /// core's function otherwise.
    ///
    /// # Errors
    ///
    /// As [`DocumentRouting::legacy_scaled`], for an index without a layout.
    pub fn routing(&self) -> Result<DocumentRouting<'_>, RoutingError> {
        match &self.layout {
            Some(layout) => Ok(DocumentRouting::Units(layout)),
            None => DocumentRouting::legacy_scaled(
                self.shards,
                self.partition_size,
                self.routing_shards,
            ),
        }
    }

    /// The shards a fan-out over the index visits, ascending: the live
    /// units of a layout, never a retired or pending one, else `0..shards`.
    pub fn live_shards(&self) -> Vec<u32> {
        match &self.layout {
            Some(layout) => IndexRouting::Units(Arc::clone(layout)).live_shards(),
            None => IndexRouting::live_of(self.shards, None),
        }
    }
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    use oss_cluster::routing::ShardMode;

    fn info(layout: Option<UnitLayout>) -> IndexInfo {
        IndexInfo {
            name: "i".into(),
            uuid: "u".into(),
            shards: 3,
            layout: layout.map(Arc::new),
            partition_size: 1,
            routing_shards: 3,
            routing_required: false,
            default_pipeline: None,
            final_pipeline: None,
            write_block: WriteBlock::default(),
            read_block: false,
            split_max_bytes: None,
            min_copies: None,
            spare: None,
            copy_gate: None,
            ebs: false,
            on_disks: false,
            merge: IndexMergePolicy::default(),
        }
    }

    #[test]
    fn an_index_holds_its_name_uuid_and_pipelines() {
        let mut plain = info(None);
        plain.name = "logs".into();
        plain.uuid = "abc123".into();
        assert_eq!(plain.held_bytes(), 4 + 6);
        let mut piped = plain.clone();
        piped.default_pipeline = Some("first".into());
        piped.final_pipeline = Some("finally".into());
        assert_eq!(piped.held_bytes(), 4 + 6 + 5 + 7);
        piped.default_pipeline = None;
        assert_eq!(piped.held_bytes(), 4 + 6 + 7);
    }

    // docs/specs/shard-modes AC-5
    #[test]
    fn a_layout_routes_and_lists_its_live_units_only() {
        let initial = UnitLayout::initial(ShardMode::Adaptive, 3).unwrap();
        let split = initial.apply(initial.plan_split(0).unwrap()).unwrap();
        let moded = info(Some(split.clone()));
        assert_eq!(moded.live_shards(), vec![1, 2]);
        for id in ["a", "b", "c", "d"] {
            assert_eq!(
                moded.routing().unwrap().shard_for(id, None).unwrap(),
                split.unit_for_routing(id).id
            );
        }
        let legacy = info(None);
        assert_eq!(legacy.live_shards(), vec![0, 1, 2]);
        assert_eq!(
            legacy.routing().unwrap(),
            DocumentRouting::legacy_scaled(3, 1, 3).unwrap()
        );
    }
}
