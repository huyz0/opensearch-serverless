//! A writer's view of its indexes, read from the descriptors.
//!
//! Ported from the routing reads of `serverless/shell/src/main/java/org/opensearch/serverless/metadata/ServerlessIndexResolver.java`
//! (`IndexMetadata`'s routing partition size, routing shards and the mapping's
//! `_routing.required`), over `oss-meta`'s descriptor store.

use std::sync::Arc;

use oss_format::IndexRecord;
use oss_meta::{DescriptorStore, Target};
use oss_rest::Exception;
use oss_writer::bulk::{IndexGate, IndexInfo, ItemResult, Owner, Planned, Purpose, WriteBlock};
use oss_writer::mapping::Mapping;
use oss_writer::mapping::json::{Json, parse};

use crate::index_cache::{CachedIndex, IndexCache, Lookup, Stamp};

mod doc_alias;
use crate::writer::Routes;

/// Routes whose indexes are the descriptors' and whose shards are all this
/// node's.
pub struct DescriptorRoutes {
    descriptors: DescriptorStore,
    buffer_bytes: usize,
    cache: Option<Arc<IndexCache>>,
}

impl DescriptorRoutes {
    /// Routes over `descriptors`, each lookup reading through a buffer of
    /// `buffer_bytes` (a descriptor that does not fit is no index).
    pub fn new(descriptors: DescriptorStore, buffer_bytes: usize) -> Self {
        Self {
            descriptors,
            buffer_bytes,
            cache: None,
        }
    }

    /// Keeps the indexes a lookup reads in `cache`, shared with the other
    /// routes of the node, which confirms them by the change stripes.
    #[must_use]
    pub fn with_cache(mut self, cache: Arc<IndexCache>) -> Self {
        self.cache = Some(cache);
        self
    }
}

/// The value of `key` in settings JSON, flat or nested, as text, whether
/// stored as a string or a number.
fn scalar(settings: &[(String, Json)], key: &str) -> Option<String> {
    let value = settings
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .or_else(|| nested(settings, key))?;
    match value {
        // ALLOC: one short value, only for an index that sets the key.
        Json::Num(text) | Json::Str(text) => Some(text.trim().to_owned()),
        _ => None,
    }
}

/// The value of `key` in settings JSON, flat (`"index.a.b"`) or nested
/// (`{"index":{"a":{"b":..}}}`), as a number.
fn number(settings: &[(String, Json)], key: &str) -> Option<u32> {
    let value = settings
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .or_else(|| nested(settings, key))?;
    match value {
        Json::Num(text) | Json::Str(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// `index.serverless.split.max_unit_bytes`, flat or nested, when set and
/// within the setting's bounds.
fn split_max_bytes(settings: &[(String, Json)]) -> Option<u64> {
    let setting = &crate::writer::INDEX_SPLIT_MAX_UNIT_BYTES;
    let value = settings
        .iter()
        .find(|(k, _)| k == setting.key())
        .map(|(_, v)| v)
        .or_else(|| nested(settings, setting.key()))?;
    match value {
        Json::Num(text) | Json::Str(text) => setting
            .parse(text.trim())
            .ok()
            .and_then(|v| u64::try_from(v).ok()),
        _ => None,
    }
}

/// `index.serverless.copies.min`, flat or nested, when set and within the
/// setting's bounds.
///
/// An index on node disks (`on_disks`) takes its own count, never the
/// cluster's, and never fewer than two (docs/specs/ebs-accept).
fn min_copies(settings: &[(String, Json)], on_disks: bool) -> Option<usize> {
    let own = count(settings, &crate::copies_setting::INDEX_MIN_COPIES);
    if on_disks {
        let floor = crate::copies_setting::EBS_MIN_COPIES;
        return Some(own.map_or(floor, |n| n.max(floor)));
    }
    own
}

/// The count `setting` names, flat or nested, when set and within its bounds.
fn count(settings: &[(String, Json)], setting: &oss_types::settings::IntSetting) -> Option<usize> {
    let value = settings
        .iter()
        .find(|(k, _)| k == setting.key())
        .map(|(_, v)| v)
        .or_else(|| nested(settings, setting.key()))?;
    match value {
        Json::Num(text) | Json::Str(text) => setting
            .parse(text.trim())
            .ok()
            .and_then(|v| usize::try_from(v).ok()),
        _ => None,
    }
}

/// The value of `key`, flat or nested, when present.
pub(crate) fn value_of<'a>(settings: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    settings
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .or_else(|| nested(settings, key))
}

/// Whether the settings name a storage mode other than `hybrid`: any value
/// present that is not the text `hybrid` counts, so an unreadable mode
/// never relaxes what the index needs (docs/specs/ebs-opt-in). Kept beside
/// the engine's caps as a fail-closed guard for settings shapes the flat
/// reading in `oss_format` does not see (an empty object, a repeated key).
pub(crate) fn off_hybrid(settings: &[(String, Json)]) -> bool {
    value_of(settings, crate::copies_setting::STORAGE_MODE.key()).is_some_and(|v| match v {
        // A null names no mode, as `oss_format::EngineCaps::of_settings` resolves it.
        Json::Null => false,
        Json::Str(text) => text.trim() != "hybrid",
        _ => true,
    })
}

/// The index's own gate mode: always enforce for an engine whose copies
/// are its durability (or settings naming a mode other than `hybrid`),
/// else `index.serverless.copies.publish_gate` when set to a value it takes.
fn copy_gate(settings: &[(String, Json)], durable_copies: bool) -> Option<IndexGate> {
    use crate::copies_setting::INDEX_PUBLISH_GATE;
    if durable_copies || off_hybrid(settings) {
        return Some(IndexGate::Enforce);
    }
    let Json::Str(text) = value_of(settings, INDEX_PUBLISH_GATE.key())? else {
        return None;
    };
    match INDEX_PUBLISH_GATE.parse(text.trim()) {
        Ok("off") => Some(IndexGate::Off),
        Ok("observe") => Some(IndexGate::Observe),
        Ok("enforce") => Some(IndexGate::Enforce),
        _ => None,
    }
}

/// `index.unassigned.node_left.delayed_timeout` in a descriptor's settings
/// JSON, milliseconds, when set to a time value.
#[cfg(all(feature = "reader", feature = "writer"))]
pub(crate) fn index_node_left_delayed_millis(settings: &[u8]) -> Option<u64> {
    const KEY: &str = "index.unassigned.node_left.delayed_timeout";
    let Ok(Json::Obj(members)) = parse(settings) else {
        return None;
    };
    match value_of(&members, KEY)? {
        Json::Str(text) => crate::time_value::time_millis(KEY, text.trim()).ok(),
        _ => None,
    }
}

/// `index.serverless.copies.min` in a descriptor's settings, when set and
/// within bounds; on an `ebs` index, its own count floored at two.
pub(crate) fn index_min_copies(record: &IndexRecord<'_>) -> Option<usize> {
    let durable_copies = oss_format::EngineCaps::of(record).copies_are_durability;
    match parse(record.settings) {
        Ok(Json::Obj(members)) => min_copies(&members, durable_copies),
        _ => durable_copies.then_some(crate::copies_setting::EBS_MIN_COPIES),
    }
}

/// Whether the boolean setting `key` is `true`, as a bool or as text, flat or nested.
fn is_on(settings: &[(String, Json)], key: &str) -> bool {
    match value_of(settings, key) {
        Some(Json::Bool(on)) => *on,
        Some(Json::Str(text)) => text.trim() == "true",
        _ => false,
    }
}

/// The write block the index's settings name.
fn write_block(settings: &[(String, Json)]) -> WriteBlock {
    // A follower's mark counts only beside its block: a clone whose block
    // was lifted is an index like any other.
    let mark = value_of(settings, oss_writer::bulk::FOLLOWER_KEY);
    let marked = matches!(mark, Some(Json::Str(leader)) if !leader.is_empty());
    if marked && is_on(settings, "index.blocks.write") {
        WriteBlock::Following
    } else if is_on(settings, oss_format::CLOSED_KEY)
        || is_on(settings, "index.blocks.write")
        || is_on(settings, "index.blocks.read_only")
    {
        WriteBlock::Full
    } else if is_on(settings, "index.blocks.read_only_allow_delete") {
        WriteBlock::AllowDelete
    } else {
        WriteBlock::None
    }
}

/// The pipeline id `key` names in settings JSON, flat or nested; none when
/// unset or empty.
fn text(settings: &[(String, Json)], key: &str) -> Option<String> {
    let value = settings
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .or_else(|| nested(settings, key))?;
    match value {
        // ALLOC: one id, only for an index that sets one.
        Json::Str(id) if !id.is_empty() => Some(id.to_string()),
        _ => None,
    }
}

fn nested<'a>(settings: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    let mut members = settings;
    let mut parts = key.split('.').peekable();
    while let Some(part) = parts.next() {
        let (_, value) = members.iter().find(|(k, _)| k == part)?;
        if parts.peek().is_none() {
            return Some(value);
        }
        match value {
            Json::Obj(inner) => members = inner,
            _ => return None,
        }
    }
    None
}

impl DescriptorRoutes {
    /// What `name` stands for, in one register read when no cache holds
    /// it: an index, or with a `purpose`, the member of an alias it picks.
    /// With `strict`, a read the store did not answer is an error, never none.
    fn lookup(
        &self,
        name: &str,
        purpose: Option<Purpose>,
        strict: bool,
    ) -> Result<Option<IndexInfo>, Exception> {
        let stamp = match self.cache.as_deref().map(|c| c.lookup(name)) {
            Some(Lookup::Hit(info)) => return Ok(Some(info)),
            Some(Lookup::Miss(stamp)) => Some(stamp),
            Some(Lookup::Uncached) | None => None,
        };
        self.read_index(name, purpose, strict, stamp)
    }

    fn read_index(
        &self,
        name: &str,
        purpose: Option<Purpose>,
        strict: bool,
        stamp: Option<Stamp>,
    ) -> Result<Option<IndexInfo>, Exception> {
        // ALLOC: one buffer a lookup, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let held = match self.descriptors.resolve(name, &mut buf) {
            Ok(held) => held,
            // A write never takes a store that did not answer for a missing
            // index, which it would try to create (docs/specs/ebs-own-reopen).
            Err(oss_meta::MetaError::Blob(e)) if strict => {
                // ALLOC: error path; one message.
                return Err(oss_writer::bulk::lookup_unavailable(name, &e.to_string()));
            }
            Err(_) => return Ok(None),
        };
        match held.target {
            Target::Index(record) => {
                let Some((info, effort)) = info(&record) else {
                    return Ok(None);
                };
                if let (Some(cache), Some(stamp)) = (&self.cache, stamp) {
                    cache.keep(
                        name,
                        &CachedIndex::Routing {
                            info: info.clone(),
                            effort,
                        },
                        stamp,
                    );
                }
                Ok(Some(info))
            }
            // The alias is read again on every request and never kept; its
            // member is looked up, and fenced, as an index named directly.
            Target::Alias(alias) if !alias.data_stream => {
                let Some(purpose) = purpose else {
                    return Ok(None);
                };
                let member = doc_alias::member(&alias, purpose)?;
                self.lookup(member, None, true)
            }
            Target::Alias(_) | Target::Absent => Ok(None),
        }
    }
}

impl Routes for DescriptorRoutes {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.lookup(name, None, false).ok().flatten()
    }

    fn resolve(&self, name: &str, purpose: Purpose) -> Result<Option<IndexInfo>, Exception> {
        self.lookup(name, Some(purpose), true)
    }

    fn cached(&self, name: &str) -> Option<IndexInfo> {
        self.cache.as_deref()?.peek(name)
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        group
            .iter()
            .map(|_| ItemResult::Failed {
                status: 503,
                // ALLOC: error path; one exception an item.
                error: Exception::new("no_owner", "this node forwards to no other node"),
            })
            .collect()
    }
}

/// The index a descriptor describes; none for one a restore has not
/// finished, or whose layout does not read.
fn info(record: &IndexRecord<'_>) -> Option<(IndexInfo, Option<usize>)> {
    let (info, settings) = descriptor_info(record, true)?;
    Some((info, knn_effort(&settings)))
}

/// Index options used by refresh, which does not route document IDs.
/// The decoded visibility also controls wildcard refresh selection.
pub(crate) fn refresh_info(record: &IndexRecord<'_>) -> Option<(IndexInfo, bool)> {
    let (info, settings) = descriptor_info(record, false)?;
    Some((info, is_on(&settings, "index.hidden")))
}

fn descriptor_info(
    record: &IndexRecord<'_>,
    documents: bool,
) -> Option<(IndexInfo, Vec<(String, Json)>)> {
    // An index a restore has not finished takes no write.
    if oss_format::is_restoring(record.settings) {
        return None;
    }
    let settings = match parse(record.settings) {
        Ok(Json::Obj(members)) => members,
        _ => Vec::new(),
    };
    let shards = record.number_of_shards;
    let caps = oss_format::EngineCaps::of(record);
    let routing_required = documents
        && record
            .mapping
            .as_deref()
            .and_then(|text| Mapping::from_descriptor(Some(text)).ok())
            .is_some_and(|m| m.routing_required());
    let info = IndexInfo {
        // ALLOC: two names a lookup.
        name: record.name.to_string(),
        uuid: record.uuid.to_string(),
        shards,
        // A layout that does not read routes nothing: the index is
        // treated as unknown rather than routed by core's function.
        layout: match record.unit_layout {
            Some(bytes) => Some(std::sync::Arc::new(
                oss_cluster::routing::UnitLayout::parse(bytes).ok()?,
            )),
            None => None,
        },
        partition_size: number(&settings, "index.routing_partition_size").unwrap_or(1),
        routing_shards: number(&settings, "index.number_of_routing_shards").unwrap_or(shards),
        routing_required,
        write_block: write_block(&settings),
        read_block: is_on(&settings, "index.blocks.read")
            || is_on(&settings, oss_format::CLOSED_KEY),
        split_max_bytes: split_max_bytes(&settings),
        min_copies: min_copies(&settings, caps.copies_are_durability),
        spare: count(&settings, &crate::copies_setting::INDEX_SPARE),
        copy_gate: copy_gate(&settings, caps.copies_are_durability),
        merge: crate::writer::merging::policy::policy(|key| scalar(&settings, key)),
        // Unparseable settings count as quorum-logged, as the opener reads them.
        quorum_logged: crate::write_log::storage_quorum_logged(record.settings),
        caps,
        default_pipeline: text(&settings, "index.default_pipeline"),
        final_pipeline: text(&settings, "index.final_pipeline"),
    };
    Some((info, settings))
}

fn knn_effort(settings: &[(String, Json)]) -> Option<usize> {
    number(settings, oss_format::KNN_EF_SEARCH)
        .filter(|&effort| effort >= 2 && i32::try_from(effort).is_ok())
        .and_then(|effort| usize::try_from(effort).ok())
}

#[cfg(feature = "reader")]
impl crate::search::KnnEffortSource for DescriptorRoutes {
    fn effort(
        &self,
        index: &str,
        uuid: &str,
        budget: &oss_mem::MemoryBudget,
    ) -> Result<Option<Option<usize>>, oss_mem::Exhausted> {
        // Without a confirmation cache, querying a setting would cost a
        // descriptor read every time. Use the opened descriptor in that mode.
        let Some(cache) = self.cache.as_ref() else {
            return Ok(None);
        };
        match cache.lookup_knn_effort(index, uuid) {
            Lookup::Hit(effort) => return Ok(effort),
            Lookup::Uncached => return Ok(None),
            Lookup::Miss(_) => {}
        }
        let _fill = cache.lock_effort_fill(index);
        let stamp = match cache.lookup_knn_effort(index, uuid) {
            Lookup::Hit(effort) => return Ok(effort),
            Lookup::Miss(stamp) => stamp,
            Lookup::Uncached => return Ok(None),
        };
        let _descriptor = budget.try_reserve(oss_mem::Pool::RequestBodies, self.buffer_bytes)?;
        // ALLOC: one descriptor buffer, reserved above.
        let mut buf = vec![0u8; self.buffer_bytes];
        let Ok(held) = self.descriptors.resolve(index, &mut buf) else {
            return Ok(None);
        };
        let Target::Index(record) = held.target else {
            return Ok(None);
        };
        if record.uuid != uuid {
            return Ok(None);
        }
        // Short JSON keys use more bytes in the parser's objects than on
        // the wire. Reserve for the settings before parsing them.
        let _settings = budget.try_reserve(
            oss_mem::Pool::RequestBodies,
            record.settings.len().saturating_mul(64),
        )?;
        if oss_format::is_restoring(record.settings) {
            return Ok(None);
        }
        let effort = match parse(record.settings) {
            Ok(Json::Obj(settings)) => knn_effort(&settings),
            _ => None,
        };
        cache.keep(
            index,
            &CachedIndex::Effort {
                uuid: uuid.to_owned(),
                effort,
            },
            stamp,
        );
        Ok(Some(effort))
    }
}

#[cfg(all(feature = "reader", feature = "coordinator"))]
impl crate::search::LayoutSource for DescriptorRoutes {
    fn layout(
        &self,
        index: &str,
    ) -> Option<Option<std::sync::Arc<oss_cluster::routing::UnitLayout>>> {
        Routes::index(self, index).map(|info| info.layout)
    }
}

#[cfg(test)]
#[path = "descriptor_routes_write_log_tests.rs"]
mod write_log_tests;

#[cfg(test)]
#[path = "descriptor_routes_tests.rs"]
mod tests;
