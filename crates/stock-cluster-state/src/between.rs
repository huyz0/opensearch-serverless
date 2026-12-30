//! Diffs made from two states, as a cluster manager makes them before it
//! publishes (`ClusterState.diff(previous)`).
//!
//! Ported from 3.10.0's `DiffableUtils.JdkMapDiff` (deletes from the keys
//! before, then diffs and upserts in the order after), the
//! `AbstractDiffable` complete diff, `DiffableStringMap`'s diff,
//! `IndexMetadataDiff`, `MetadataDiff`, `RoutingTableDiff` and
//! `ClusterStateDiff`, and the customs' own diffs through their codecs.
//! A value shared by both states (`Arc`) is unchanged without comparing.

use std::hash::Hash;
use std::sync::Arc;

use crate::ClusterState;
use crate::ClusterStateDiff;
use crate::ctx::WireCtx;
use crate::custom::{Custom, CustomDiff, CustomScope};
use crate::diff::{CompleteDiff, MapDiff};
use crate::error::StateError;
use crate::map::Map;
use crate::metadata::index::IndexMetadata;
use crate::metadata::index_diff::IndexMetadataDiff;
use crate::metadata::parts::{StringMap, StringMapDiff};
use crate::metadata::{Metadata, MetadataDiff};
use crate::routing::{RoutingTable, RoutingTableDiff};
use crate::wire::generic::GenericValue;

/// How one value of a map changed.
#[derive(Debug)]
pub enum Change<V, D> {
    /// Equal before and after: not in the diff.
    Same,
    /// Changed, written as a diff of the value.
    Diff(D),
    /// Changed, written whole (a value that has no diff).
    Whole(V),
}

/// A value whose diff is complete (`AbstractDiffable.diff`).
pub fn complete<T: Clone + PartialEq>(before: &T, after: &T) -> Change<T, CompleteDiff<T>> {
    if before == after {
        Change::Same
    } else {
        Change::Diff(CompleteDiff(Some(after.clone())))
    }
}

/// A value with no diff: written whole when it changed.
pub fn whole<T: Clone + PartialEq, D>(before: &T, after: &T) -> Change<T, D> {
    if before == after {
        Change::Same
    } else {
        Change::Whole(after.clone())
    }
}

/// A shared value whose diff is complete; one held by both states is
/// unchanged at once.
fn shared_complete<T: PartialEq>(
    before: &Arc<T>,
    after: &Arc<T>,
) -> Change<Arc<T>, CompleteDiff<Arc<T>>> {
    if Arc::ptr_eq(before, after) || before == after {
        Change::Same
    } else {
        Change::Diff(CompleteDiff(Some(Arc::clone(after))))
    }
}

impl<K: Hash + Eq + Clone, V: Clone, D> MapDiff<K, V, D> {
    /// The diff from `before` to `after` (`JdkMapDiff`): keys gone, in
    /// the order before; then each key of `after` new (upserted) or
    /// changed as `change` says, in the order after.
    pub fn between(
        before: &Map<K, V>,
        after: &Map<K, V>,
        mut change: impl FnMut(&V, &V) -> Change<V, D>,
    ) -> Self {
        let deletes = before
            .keys()
            .filter(|key| !after.contains_key(*key))
            .cloned()
            .collect();
        let mut diffs = Vec::new();
        let mut upserts = Vec::new();
        for (key, value) in after.iter() {
            match before.get(key) {
                None => upserts.push((key.clone(), value.clone())),
                Some(previous) => match change(previous, value) {
                    Change::Same => {}
                    Change::Diff(diff) => diffs.push((key.clone(), diff)),
                    Change::Whole(value) => upserts.push((key.clone(), value)),
                },
            }
        }
        Self {
            deletes,
            diffs,
            upserts,
        }
    }
}

impl<T: Clone + PartialEq> CompleteDiff<T> {
    /// `after`, unless it equals `before`.
    pub fn between(before: &T, after: &T) -> Self {
        Self((before != after).then(|| after.clone()))
    }
}

impl StringMapDiff {
    /// `DiffableStringMapDiff(before, after)`: keys gone, then every key
    /// after that is new or holds another value.
    pub fn between(before: &StringMap, after: &StringMap) -> Self {
        let (old, new) = (before.entries(), after.entries());
        let find = |entries: &[(String, GenericValue)], key: &str| {
            entries
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v.clone())
        };
        let deletes = old
            .iter()
            .filter(|(key, _)| find(new, key).is_none())
            .map(|(key, _)| key.clone())
            .collect();
        let upserts = new
            .iter()
            .filter(|(key, value)| find(old, key).as_ref() != Some(value))
            .filter_map(|(key, value)| match value {
                GenericValue::String(text) => Some((key.clone(), text.clone())),
                _ => None,
            })
            .collect();
        Self { deletes, upserts }
    }
}

impl IndexMetadataDiff {
    /// `IndexMetadataDiff(before, after)`.
    pub fn between(before: &IndexMetadata, after: &IndexMetadata) -> Self {
        Self {
            name: after.name.clone(),
            routing_num_shards: after.routing_num_shards,
            version: after.version,
            mapping_version: after.mapping_version,
            settings_version: after.settings_version,
            aliases_version: after.aliases_version,
            state: after.state,
            settings: after.settings.clone(),
            mappings: MapDiff::between(&before.mappings, &after.mappings, complete),
            aliases: MapDiff::between(&before.aliases, &after.aliases, complete),
            custom_data: MapDiff::between(&before.custom_data, &after.custom_data, |b, a| {
                if b == a {
                    Change::Same
                } else {
                    Change::Diff(StringMapDiff::between(b, a))
                }
            }),
            in_sync_allocation_ids: MapDiff::between(
                &before.in_sync_allocation_ids,
                &after.in_sync_allocation_ids,
                whole,
            ),
            rollover_infos: MapDiff::between(
                &before.rollover_infos,
                &after.rollover_infos,
                complete,
            ),
            system: after.system,
            context: after.context.clone(),
            ingestion_paused: after.ingestion_paused,
            split_shards: CompleteDiff::between(&before.split_shards, &after.split_shards),
            primary_terms: after.primary_terms.clone(),
        }
    }
}

/// A diff of a map of customs.
type CustomsDiff = MapDiff<String, Box<dyn Custom>, Box<dyn CustomDiff>>;

/// The diff of two maps of customs, each changed custom in its own form.
fn customs_between(
    before: &Map<String, Box<dyn Custom>>,
    after: &Map<String, Box<dyn Custom>>,
    scope: CustomScope,
    ctx: &WireCtx<'_>,
) -> Result<CustomsDiff, StateError> {
    let mut failed = None;
    let diff = MapDiff::between(before, after, |b, a| {
        if b.eq_custom(a.as_ref()) {
            return Change::Same;
        }
        match ctx
            .customs()
            .codec(scope, a.name())
            .and_then(|codec| codec.diff(b.as_ref(), a.as_ref()))
        {
            Ok(diff) => Change::Diff(diff),
            Err(error) => {
                failed.get_or_insert(error);
                Change::Same
            }
        }
    });
    failed.map_or(Ok(diff), Err)
}

impl MetadataDiff {
    /// `MetadataDiff(before, after)`.
    ///
    /// # Errors
    ///
    /// A custom the registry has no codec for.
    pub fn between(
        before: &Metadata,
        after: &Metadata,
        ctx: &WireCtx<'_>,
    ) -> Result<Self, StateError> {
        Ok(Self {
            cluster_uuid: after.cluster_uuid.clone(),
            cluster_uuid_committed: after.cluster_uuid_committed,
            version: after.version,
            coordination: after.coordination.clone(),
            transient_settings: after.transient_settings.clone(),
            persistent_settings: after.persistent_settings.clone(),
            hashes_of_consistent_settings: StringMapDiff::between(
                &before.hashes_of_consistent_settings,
                &after.hashes_of_consistent_settings,
            ),
            indices: MapDiff::between(&before.indices, &after.indices, |b, a| {
                if Arc::ptr_eq(b, a) || b == a {
                    Change::Same
                } else {
                    Change::Diff(IndexMetadataDiff::between(b, a))
                }
            }),
            templates: MapDiff::between(&before.templates, &after.templates, complete),
            customs: customs_between(&before.customs, &after.customs, CustomScope::Metadata, ctx)?,
        })
    }
}

impl RoutingTableDiff {
    /// `RoutingTableDiff(before, after)`.
    pub fn between(before: &RoutingTable, after: &RoutingTable) -> Self {
        Self {
            version: after.version,
            indices: MapDiff::between(&before.indices, &after.indices, shared_complete),
        }
    }
}

impl ClusterStateDiff {
    /// `ClusterState.diff(previous)`: the diff that makes `after` of
    /// `before`.
    ///
    /// # Errors
    ///
    /// A custom the registry has no codec for.
    pub fn between(
        before: &ClusterState,
        after: &ClusterState,
        ctx: &WireCtx<'_>,
    ) -> Result<Self, StateError> {
        Ok(Self {
            cluster_name: after.cluster_name.clone(),
            from_uuid: before.state_uuid.clone(),
            to_uuid: after.state_uuid.clone(),
            to_version: after.version,
            routing_table: RoutingTableDiff::between(&before.routing_table, &after.routing_table),
            nodes: CompleteDiff::between(&before.nodes, &after.nodes),
            metadata: MetadataDiff::between(&before.metadata, &after.metadata, ctx)?,
            blocks: CompleteDiff::between(&before.blocks, &after.blocks),
            customs: customs_between(
                &before.customs,
                &after.customs,
                CustomScope::ClusterState,
                ctx,
            )?,
            minimum_cluster_manager_nodes: after.minimum_cluster_manager_nodes,
        })
    }
}
