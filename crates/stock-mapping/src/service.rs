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
use crate::validate;

/// One index after the request.
#[derive(Debug, Clone, PartialEq)]
pub struct Applied {
    /// The index metadata to publish: the merged mapping, its mapping
    /// version raised when the mapping changed, its version raised.
    pub index: IndexMetadata,
    /// Whether the mapping changed.
    pub changed: bool,
}

/// One index as the request finds it: its context and its mapping as
/// Java recovers it, then the update parsed and merged into it.
struct Prepared<'a> {
    index: &'a IndexMetadata,
    ctx: IndexContext,
    existing: Option<Recovered>,
    update: Option<Mapping>,
    merged: Option<Mapping>,
}

/// An index's mapping as recovered, with the text it was stored as.
pub(crate) struct Recovered {
    pub mapping: Mapping,
    stored: Vec<u8>,
}

/// Applies the mapping `source` to `indices`, as Java's put mapping task
/// does: every index is checked before any is merged, and any failure fails
/// the whole request. Answers `None` when no mapping changed (Java then
/// publishes nothing), else every index with its new metadata.
///
/// A batch of requests is applied one call at a time, each over the index
/// metadata the call before it answered.
///
/// `max_source_bytes` bounds the update, each existing mapping once
/// inflated, and each merged mapping: past it the request is refused, so a
/// mapping this port publishes can always be read back.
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
    if source.len() > max_source_bytes {
        return Err(Failure::unsupported(format_args!(
            "a mapping update of {} bytes, past the limit of {max_source_bytes}",
            source.len()
        )));
    }
    // `execute`: each index's mapper service, its mapping recovered.
    // ALLOC: one entry per index the request names.
    let mut prepared = Vec::with_capacity(indices.len());
    for index in indices {
        prepared.push(recover_index(index, max_source_bytes)?);
    }
    // `applyRequest`'s first loop: the update parsed for each index, and
    // the merge simulated (its result kept: the real merge is the same).
    let update_source = parse_json(source)?;
    for p in &mut prepared {
        let existing_type = p.existing.as_ref().map(|e| e.mapping.type_name());
        let update = Mapping::parse(
            &p.ctx,
            SINGLE_MAPPING_NAME,
            existing_type,
            &update_source,
            Source::Update,
        )?;
        if let Some(existing) = &p.existing {
            p.merged = Some(existing.mapping.merge(&p.ctx, &update)?);
        }
        p.update = Some(update);
    }
    // The second loop: `internalMerge`, the source compared, the versions.
    // ALLOC: one entry per index the request names.
    let mut applied = Vec::with_capacity(prepared.len());
    let mut any = false;
    for p in prepared {
        let Some(update) = p.update else { continue };
        validate::type_name(update.type_name())?;
        let merged = p.merged.unwrap_or(update).settle(&p.ctx, Source::Update)?;
        let text = merged.source(&p.ctx);
        if text.len() > max_source_bytes {
            return Err(Failure::unsupported(format_args!(
                "a merged mapping of {} bytes, past the limit of {max_source_bytes}",
                text.len()
            )));
        }
        let changed = p
            .existing
            .as_ref()
            .is_none_or(|e| e.mapping.source(&p.ctx) != text);
        any |= changed;
        applied.push((p.index, p.ctx, p.existing, merged, changed));
    }
    if !any {
        return Ok(None);
    }
    let applied = applied
        .into_iter()
        .map(|(index, ctx, existing, merged, changed)| {
            let mut index = index.clone();
            // `putMapping(new MappingMetadata(mapper.mappingSource()))`: the
            // stored bytes are kept where Java would write the same text.
            let rewrite = changed
                || existing
                    .as_ref()
                    .is_some_and(|e| e.mapping.source(&ctx).as_bytes() != e.stored.as_slice());
            if rewrite {
                index.mappings = single(mapping_metadata(&ctx, &merged));
            }
            if changed {
                index.mapping_version = index.mapping_version.saturating_add(1);
            }
            index.version = index.version.saturating_add(1);
            Applied { index, changed }
        })
        // ALLOC: one entry per index the request names.
        .collect();
    Ok(Some(applied))
}

/// `createIndexMapperService` and `merge(indexMetadata, MAPPING_RECOVERY)`
/// for one index.
fn recover_index(index: &IndexMetadata, max_source_bytes: usize) -> Result<Prepared<'_>> {
    let mut ctx = context_of(index)?;
    let existing = match index.mappings.iter().next() {
        None => None,
        Some((type_name, metadata)) => {
            Some(recover(&mut ctx, type_name, metadata, max_source_bytes)?)
        }
    };
    Ok(Prepared {
        index,
        ctx,
        existing,
        update: None,
        merged: None,
    })
}

/// What the type parsers read of the index's settings.
pub(crate) fn context_of(index: &IndexMetadata) -> Result<IndexContext> {
    let settings = index.settings.0.iter().flat_map(|(key, value)| {
        let items: Vec<&str> = match value {
            // ALLOC: one entry per value of one index setting.
            SettingValue::Null => Vec::new(),
            SettingValue::String(s) => vec![s.as_str()],
            SettingValue::List(items) => items.iter().map(String::as_str).collect(),
        };
        items.into_iter().map(move |v| (key.as_str(), v))
    });
    IndexContext::from_settings(&index.name, settings)
}

/// `MapperService.merge(indexMetadata, MAPPING_RECOVERY)`. Java already
/// holds this mapping, so a failure to read it is this port's, and refused;
/// `ctx` then trusts the date formats and locales the mapping holds.
pub(crate) fn recover(
    ctx: &mut IndexContext,
    type_name: &str,
    metadata: &MappingMetadata,
    max_source_bytes: usize,
) -> Result<Recovered> {
    let stored = oss_transport::frame::inflate_bounded(&metadata.source.bytes, max_source_bytes)
        .map_err(|e| {
            Failure::unsupported(format_args!("a mapping source that does not inflate ({e})"))
        })?;
    ctx.trust_all();
    let mapping = parse_json(&stored)
        .and_then(|source| {
            let parsed = Mapping::parse(ctx, type_name, None, &source, Source::Existing)?;
            ctx.trust_strings_of(&source);
            parsed.settle(ctx, Source::Existing)
        })
        .map_err(|e| match e.kind {
            Kind::Unsupported => e,
            _ => Failure::unsupported(format_args!(
                "an index mapping it cannot recover as Java does ([{}]: {}: {})",
                ctx.index,
                e.kind.java_name(),
                e.message
            )),
        })?;
    Ok(Recovered { mapping, stored })
}

/// `XContentHelper.convertToMap`: malformed JSON is Java's error; past this
/// port's own bounds (size, nesting), a refusal.
fn parse_json(bytes: &[u8]) -> Result<Json> {
    if bytes.len() > json::MAX_MAPPING_BYTES || depth(bytes) > json::MAX_DEPTH {
        return Err(Failure::unsupported(
            "a mapping source past this port's size or nesting bounds",
        ));
    }
    json::parse(bytes)
        .map_err(|_| Failure::new(Kind::OpenSearchParse, "Failed to parse content to map"))
}

/// The deepest nesting of objects and arrays in JSON text, strings skipped.
fn depth(bytes: &[u8]) -> usize {
    let (mut depth, mut deepest, mut in_string, mut escaped) = (0usize, 0usize, false, false);
    for &b in bytes {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// `new MappingMetadata(mapper.mappingSource())`.
fn mapping_metadata(ctx: &IndexContext, mapping: &Mapping) -> MappingMetadata {
    let json = mapping.source(ctx);
    MappingMetadata {
        // ALLOC: bounded by the mapping source, which `max_source_bytes` bounds.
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
pub(crate) mod tests;
