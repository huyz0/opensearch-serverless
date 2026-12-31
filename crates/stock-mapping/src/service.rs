//! `MetadataMappingService.PutMappingExecutor.applyRequest`: one put
//! mapping request (a dynamic `auto_put` or an explicit put) over the
//! indices it names, from their index metadata to the index metadata the
//! leader publishes.

use oss_doc::mapping::json::{self, Json};
use oss_stock_cluster_state::metadata::alias::CompressedXContent;
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::metadata::parts::MappingMetadata;
use oss_stock_cluster_state::{Map, SettingValue};

use crate::ctx::IndexContext;
use crate::error::{Failure, Kind, Result};
use crate::mapping::{Mapping, SINGLE_MAPPING_NAME, Source};

/// One index after the request.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    /// The index metadata to publish: the merged mapping, its mapping
    /// version raised when the mapping changed, its version raised.
    pub index: IndexMetadata,
    /// Whether the mapping changed.
    pub changed: bool,
}

/// One index as the request finds it.
struct Prepared<'a> {
    index: &'a IndexMetadata,
    ctx: IndexContext,
    existing: Option<Mapping>,
    update: Mapping,
}

/// Applies the mapping `source` to `indices`, as Java's put mapping task
/// does: every index is checked before any is merged, and any failure fails
/// the whole request. Answers `None` when no mapping changed (Java then
/// publishes nothing), else every index with its new metadata.
///
/// `max_source_bytes` bounds each existing mapping once inflated.
///
/// # Errors
///
/// Java's exception for the request, or a refusal naming what this port
/// does not merge (a [`Kind::Unsupported`] failure).
pub fn put_mapping(
    indices: &[&IndexMetadata],
    source: &[u8],
    max_source_bytes: usize,
) -> Result<Option<Vec<Applied>>> {
    let update_source = parse_json(source)?;
    // ALLOC: one entry per index the request names.
    let mut prepared = Vec::with_capacity(indices.len());
    for index in indices {
        prepared.push(prepare(index, &update_source, max_source_bytes)?);
    }
    // ALLOC: one entry per index the request names.
    let mut applied = Vec::with_capacity(prepared.len());
    let mut any = false;
    for p in prepared {
        let (merged, changed) = match &p.existing {
            Some(existing) => {
                let merged = existing
                    .merge(&p.ctx, &p.update)?
                    .settle(&p.ctx, Source::Update)?;
                let changed = merged.source(&p.ctx) != existing.source(&p.ctx);
                (merged, changed)
            }
            None => (p.update.settle(&p.ctx, Source::Update)?, true),
        };
        any |= changed;
        let mut index = p.index.clone();
        if changed {
            index.mappings = single(mapping_metadata(&p.ctx, &merged));
            index.mapping_version = index.mapping_version.saturating_add(1);
        }
        index.version = index.version.saturating_add(1);
        applied.push(Applied { index, changed });
    }
    Ok(any.then_some(applied))
}

/// The checks of the request's first loop for one index: its mapping read
/// as Java recovers it, the update parsed, and the merge tried.
fn prepare<'a>(
    index: &'a IndexMetadata,
    update_source: &Json,
    max_source_bytes: usize,
) -> Result<Prepared<'a>> {
    let settings = index.settings.0.iter().flat_map(|(key, value)| {
        let items: Vec<&str> = match value {
            SettingValue::Null => Vec::new(),
            SettingValue::String(s) => vec![s.as_str()],
            SettingValue::List(items) => items.iter().map(String::as_str).collect(),
        };
        items.into_iter().map(move |v| (key.as_str(), v))
    });
    let ctx = IndexContext::from_settings(&index.name, settings)?;
    let existing = match index.mappings.iter().next() {
        None => None,
        Some((type_name, metadata)) => Some(recover(&ctx, type_name, metadata, max_source_bytes)?),
    };
    let existing_type = existing.as_ref().map(|m| m.type_name().to_owned());
    let update = Mapping::parse(
        &ctx,
        SINGLE_MAPPING_NAME,
        existing_type.as_deref(),
        update_source,
        Source::Update,
    )?;
    if let Some(mapping) = &existing {
        mapping.merge(&ctx, &update)?;
    }
    Ok(Prepared {
        index,
        ctx,
        existing,
        update,
    })
}

/// `MapperService.merge(indexMetadata, MAPPING_RECOVERY)`.
fn recover(
    ctx: &IndexContext,
    type_name: &str,
    metadata: &MappingMetadata,
    max_source_bytes: usize,
) -> Result<Mapping> {
    let bytes = oss_transport::frame::inflate_bounded(&metadata.source.bytes, max_source_bytes)
        .map_err(|e| {
            Failure::unsupported(format_args!("a mapping source that does not inflate ({e})"))
        })?;
    let source = parse_json(&bytes)?;
    let parsed = Mapping::parse(ctx, type_name, None, &source, Source::Existing)
        .map_err(|e| e.failed_to_parse(type_name))?;
    parsed.settle(ctx, Source::Existing)
}

fn parse_json(bytes: &[u8]) -> Result<Json> {
    json::parse(bytes)
        .map_err(|_| Failure::new(Kind::OpenSearchParse, "Failed to parse content to map"))
}

/// `new MappingMetadata(mapper.mappingSource())`.
fn mapping_metadata(ctx: &IndexContext, mapping: &Mapping) -> MappingMetadata {
    let json = mapping.source(ctx);
    MappingMetadata {
        type_name: mapping.type_name().to_owned(),
        source: CompressedXContent {
            crc32: crc32fast::hash(json.as_bytes()).cast_signed(),
            bytes: oss_transport::frame::deflate(json.as_bytes()),
        },
        routing_required: mapping.metadata.routing_required(),
    }
}

fn single(metadata: MappingMetadata) -> Map<String, MappingMetadata> {
    let mut map = Map::new();
    map.insert(metadata.type_name.clone(), metadata);
    map
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
