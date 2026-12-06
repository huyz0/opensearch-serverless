//! A writer's view of its indexes, read from the descriptors.
//!
//! Ported from the routing reads of `serverless/shell/src/main/java/org/opensearch/serverless/metadata/ServerlessIndexResolver.java`
//! (`IndexMetadata`'s routing partition size, routing shards and the mapping's
//! `_routing.required`), over `oss-meta`'s descriptor store.

use std::sync::Arc;

use oss_format::IndexRecord;
use oss_meta::{DescriptorStore, Target};
use oss_rest::Exception;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned, Purpose, WriteBlock};
use oss_writer::mapping::Mapping;
use oss_writer::mapping::json::{Json, parse};

use crate::index_cache::{IndexCache, Lookup};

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

/// Whether the boolean setting `key` is `true`, as a bool or as text, flat or nested.
fn is_on(settings: &[(String, Json)], key: &str) -> bool {
    let value = settings
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v)
        .or_else(|| nested(settings, key));
    match value {
        Some(Json::Bool(on)) => *on,
        Some(Json::Str(text)) => text.trim() == "true",
        _ => false,
    }
}

/// The write block the index's settings name.
fn write_block(settings: &[(String, Json)]) -> WriteBlock {
    if is_on(settings, "index.blocks.write") || is_on(settings, "index.blocks.read_only") {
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
    fn lookup(&self, name: &str, purpose: Option<Purpose>) -> Result<Option<IndexInfo>, Exception> {
        let stamp = match self.cache.as_deref().map(|c| c.lookup(name)) {
            Some(Lookup::Hit(info)) => return Ok(Some(info)),
            Some(Lookup::Miss(stamp)) => Some(stamp),
            Some(Lookup::Uncached) | None => None,
        };
        // ALLOC: one buffer a lookup, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let Ok(held) = self.descriptors.resolve(name, &mut buf) else {
            return Ok(None);
        };
        match held.target {
            Target::Index(record) => {
                let info = info(&record);
                if let (Some(cache), Some(stamp), Some(info)) = (&self.cache, stamp, &info) {
                    cache.keep(name, info, stamp);
                }
                Ok(info)
            }
            // The alias is read again on every request and never kept; its
            // member is looked up, and fenced, as an index named directly.
            Target::Alias(alias) if !alias.data_stream => {
                let Some(purpose) = purpose else {
                    return Ok(None);
                };
                let member = doc_alias::member(&alias, purpose)?;
                Ok(Routes::index(self, member))
            }
            Target::Alias(_) | Target::Absent => Ok(None),
        }
    }
}

impl Routes for DescriptorRoutes {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        self.lookup(name, None).ok().flatten()
    }

    fn resolve(&self, name: &str, purpose: Purpose) -> Result<Option<IndexInfo>, Exception> {
        self.lookup(name, Some(purpose))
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
fn info(record: &IndexRecord<'_>) -> Option<IndexInfo> {
    descriptor_info(record, true).map(|(info, _)| info)
}

/// Index options used by refresh, which does not route document IDs.
/// The decoded visibility also controls wildcard refresh selection.
pub(crate) fn refresh_info(record: &IndexRecord<'_>) -> Option<(IndexInfo, bool)> {
    descriptor_info(record, false)
}

fn descriptor_info(record: &IndexRecord<'_>, documents: bool) -> Option<(IndexInfo, bool)> {
    // An index a restore has not finished takes no write.
    if oss_format::is_restoring(record.settings) {
        return None;
    }
    let settings = match parse(record.settings) {
        Ok(Json::Obj(members)) => members,
        _ => Vec::new(),
    };
    let shards = record.number_of_shards;
    let routing_required = documents
        && record
            .mapping
            .as_deref()
            .and_then(|text| Mapping::from_descriptor(Some(text)).ok())
            .is_some_and(|m| m.routing_required());
    let hidden = !documents && is_on(&settings, "index.hidden");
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
        split_max_bytes: split_max_bytes(&settings),
        default_pipeline: text(&settings, "index.default_pipeline"),
        final_pipeline: text(&settings, "index.final_pipeline"),
    };
    Some((info, hidden))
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
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator};
    use oss_format::{IndexRecord, mark_restoring};
    use oss_meta::DeleteMode;

    #[test]
    fn an_index_a_restore_has_not_finished_takes_no_write() {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let descriptors = DescriptorStore::new(store, "", DeleteMode::Conditional).unwrap();
        let whole = IndexRecord::new("whole", "u1", 1);
        descriptors.create(&whole, 1, &mut vec![0u8; 4096]).unwrap();
        let marked = mark_restoring(None).unwrap();
        let mut half = IndexRecord::new("half", "u2", 1);
        half.settings = &marked;
        descriptors.create(&half, 1, &mut vec![0u8; 4096]).unwrap();
        let routes = DescriptorRoutes::new(descriptors, 4096);
        assert!(routes.index("whole").is_some());
        assert!(routes.index("half").is_none());
    }
}
