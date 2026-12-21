//! The index sections of a `_cluster/state` answer: each index's
//! `metadata`, `blocks` and `routing_table` entries, written as its
//! descriptor is read, and the aliases its hints name, read once a request.

use std::collections::HashMap;
use std::fmt::Write as _;

use oss_cluster::routing::IndexRouting;
use oss_doc::mapping::json::write_str;
use oss_format::IndexRecord;
use oss_meta::{DescriptorStore, Target};
use oss_rest::RestError;

use crate::cluster_state_route::{BLOCKS, METADATA, ROUTING_TABLE};
use crate::index_route::{settings_of, write_settings};
use crate::route_util::refuse;

/// The most shards `routing_table` draws, as `_cat/shards`.
const MAX_SHARDS: usize = oss_coordinator::cat::indices::MAX_SIZE;

/// The blocks an index's settings set, as stock's `IndexMetadata` names
/// them: the setting, the block id, its description, whether it is
/// retryable, and its levels.
const INDEX_BLOCKS: [(&str, u8, &str, bool, &str); 6] = [
    (
        oss_format::CLOSED_KEY,
        4,
        "index closed",
        false,
        r#"["read","write"]"#,
    ),
    (
        "index.blocks.read_only",
        5,
        "index read-only (api)",
        false,
        r#"["write","metadata_write"]"#,
    ),
    (
        "index.blocks.read",
        7,
        "index read (api)",
        false,
        r#"["read"]"#,
    ),
    (
        "index.blocks.write",
        8,
        "index write (api)",
        false,
        r#"["write"]"#,
    ),
    (
        "index.blocks.metadata",
        9,
        "index metadata (api)",
        false,
        r#"["metadata_read","metadata_write"]"#,
    ),
    (
        "index.blocks.read_only_allow_delete",
        12,
        "disk usage exceeded flood-stage watermark, index has read-only-allow-delete block",
        true,
        r#"["write","metadata_write"]"#,
    ),
];

/// The index sections of one answer, written as each descriptor is read.
#[derive(Default)]
pub(crate) struct Sections {
    pub(crate) metadata: String,
    pub(crate) blocks: String,
    pub(crate) routing: String,
    shards: usize,
    /// Each alias read this request: the indices it names, none for a data
    /// stream or an alias that is gone.
    aliases: HashMap<String, Vec<String>>,
}

impl Sections {
    /// The bytes the sections and the alias memo hold: their capacity,
    /// which is what a reservation must cover, not their length.
    pub(crate) fn held(&self) -> usize {
        let memo: usize = self
            .aliases
            .iter()
            .map(|(k, v)| {
                k.capacity()
                    .saturating_add(v.iter().map(String::capacity).sum())
            })
            .sum();
        self.metadata
            .capacity()
            .saturating_add(self.blocks.capacity())
            .saturating_add(self.routing.capacity())
            .saturating_add(memo)
    }

    /// Writes one index into the sections `metrics` asks for, its settings
    /// flat when `flat`, reading the aliases its hints name through
    /// `alias_buf`.
    pub(crate) fn add(
        &mut self,
        descriptors: &DescriptorStore,
        record: &IndexRecord<'_>,
        (metrics, flat): (u16, bool),
        alias_buf: &mut [u8],
    ) -> Result<(), RestError> {
        let out = self;
        let settings = settings_of(record).map_err(|e| refuse(500, "index_lookup_failure", e))?;
        if metrics & METADATA != 0 {
            let aliases = aliases_of(descriptors, record, alias_buf, &mut out.aliases)?;
            let meta = &mut out.metadata;
            if !meta.is_empty() {
                meta.push(',');
            }
            write_str(meta, &record.name);
            let _ = write!(
                meta,
                ":{{\"mapping_version\":{},\"settings_version\":{},\"state\":\"{}\",\"settings\":",
                record.mapping_version,
                record.settings_version,
                if settings
                    .get(oss_format::CLOSED_KEY)
                    .is_some_and(|v| v.trim() == "true")
                {
                    "close"
                } else {
                    "open"
                }
            );
            // ALLOC: one pair a setting, bounded by the descriptor.
            let pairs: Vec<(&str, &str)> = settings
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            write_settings(meta, &pairs, flat);
            meta.push_str(",\"mappings\":");
            match record.mapping.as_deref().filter(|m| m.trim() != "{}") {
                Some(mapping) => {
                    meta.push_str("{\"_doc\":");
                    meta.push_str(mapping);
                    meta.push('}');
                }
                None => meta.push_str("{}"),
            }
            meta.push_str(",\"aliases\":[");
            for (i, alias) in aliases.iter().enumerate() {
                if i > 0 {
                    meta.push(',');
                }
                write_str(meta, alias);
            }
            meta.push_str("]}");
        }
        if metrics & BLOCKS != 0 {
            let held: Vec<_> = INDEX_BLOCKS
                .iter()
                .filter(|(key, ..)| settings.get(*key).is_some_and(|v| v.trim() == "true"))
                .collect();
            if !held.is_empty() {
                let blocks = &mut out.blocks;
                if !blocks.is_empty() {
                    blocks.push(',');
                }
                write_str(blocks, &record.name);
                blocks.push_str(":{");
                for (i, (_, id, description, retryable, levels)) in held.iter().enumerate() {
                    if i > 0 {
                        blocks.push(',');
                    }
                    let _ = write!(blocks, "\"{id}\":{{\"description\":");
                    write_str(blocks, description);
                    let _ = write!(blocks, ",\"retryable\":{retryable},\"levels\":{levels}}}");
                }
                blocks.push('}');
            }
        }
        if metrics & ROUTING_TABLE != 0 {
            let routing = &mut out.routing;
            if !routing.is_empty() {
                routing.push(',');
            }
            write_str(routing, &record.name);
            routing.push_str(":{\"shards\":{");
            let live = IndexRouting::live_of(record.number_of_shards, record.unit_layout);
            for (i, shard) in live.into_iter().enumerate() {
                out.shards = out.shards.saturating_add(1);
                if out.shards > MAX_SHARDS {
                    return Err(refuse(
                        400,
                        "too_many_shards",
                        // ALLOC: error path; the refusal's words.
                        format!(
                            "these indices have more than {MAX_SHARDS} shards: name fewer \
                             indices, or leave routing_table out"
                        ),
                    ));
                }
                if i > 0 {
                    routing.push(',');
                }
                let _ = write!(
                    routing,
                    "\"{shard}\":[{{\"state\":\"STARTED\",\"primary\":true,\"node\":null,\
                     \"relocating_node\":null,\"shard\":{shard},\"index\":"
                );
                write_str(routing, &record.name);
                routing.push_str("}]");
            }
            routing.push_str("}}");
        }
        Ok(())
    }
}

/// The aliases that name `record`, sorted: each alias its descriptor's
/// hints name, read once a request and kept only while it still names
/// the index, as `GET /{index}` checks them.
fn aliases_of(
    descriptors: &DescriptorStore,
    record: &IndexRecord<'_>,
    buf: &mut [u8],
    memo: &mut HashMap<String, Vec<String>>,
) -> Result<Vec<String>, RestError> {
    // ALLOC: one name an alias the descriptor names.
    let mut out = Vec::new();
    for hint in &record.aliased_by {
        if !memo.contains_key(hint.as_ref()) {
            let found = descriptors
                .resolve(hint, buf)
                .map_err(|e| refuse(503, "metadata_unavailable", e.to_string()))?;
            let members = match found.target {
                Target::Alias(alias) if !alias.data_stream => {
                    // ALLOC: the alias's members, bounded by its record.
                    alias.indices.iter().map(|m| m.to_string()).collect()
                }
                _ => Vec::new(),
            };
            memo.insert(hint.to_string(), members);
        }
        if memo
            .get(hint.as_ref())
            .is_some_and(|m| m.iter().any(|i| *i == record.name))
        {
            out.push(hint.to_string());
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}
