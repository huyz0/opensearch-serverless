//! The sort of a search: `SortBuilder.buildSort` and `FieldSortBuilder.build`
//! at OpenSearch 3.10.0, turning the body's sort keys into the engine's.

use lucene_search::top_field::SortField;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::dsl::SortKey;
use crate::dsl::sort::FieldSortOptions;
use crate::failure::Failure;
use crate::lucene_query::QueryContext;
use crate::search::ShardError;
use crate::search_sort_field::field_sort_with;
use crate::search_sort_nested::nested_field_sort;

/// How a key orders, and how its values read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyKind {
    Score,
    Numeric,
    /// A `double` field: a sortable long.
    Double,
    /// A `float` field: a sortable int.
    Float,
    Term,
    /// An `ip` field: its 16 bytes as a term, written as the address.
    Ip,
    /// A script's number, held as a sortable long.
    Script,
}

/// Whether a sort reads a numeric field, which needs the points open.
pub(crate) fn reads_points(kinds: &[KeyKind]) -> bool {
    kinds
        .iter()
        .any(|k| matches!(k, KeyKind::Numeric | KeyKind::Double | KeyKind::Float))
}

pub(crate) type Sort = Option<(Vec<SortField>, Vec<KeyKind>)>;

/// `SortBuilder.buildSort`: `None` for a sort by score alone.
pub(crate) fn sort_fields<S: BlobStore + 'static>(
    keys: &[SortKey],
    shard: &OpenShard<S>,
    index: &str,
    cx: Option<&QueryContext<'_>>,
) -> Result<Sort, ShardError> {
    if keys.is_empty() || keys == [SortKey::Score { ascending: false }] {
        return Ok(None);
    }
    // ALLOC: one entry a sort key, at most MAX_SORT_KEYS.
    let mut fields = Vec::with_capacity(keys.len());
    // ALLOC: one entry a sort key, at most MAX_SORT_KEYS.
    let mut kinds = Vec::with_capacity(keys.len());
    for key in keys {
        let (field, kind) = match key {
            SortKey::Score { ascending } => {
                let mut f = SortField::score();
                f.reverse = *ascending;
                (f, KeyKind::Score)
            }
            SortKey::Field {
                field,
                ascending,
                nested: None,
                options,
            } => field_sort_with(field, !*ascending, options, shard, index)?,
            SortKey::Field {
                field,
                ascending,
                nested: Some(nested),
                options,
            } => {
                if !options.is_default() {
                    return Err(ShardError::bad_request(Failure::plain(
                        "illegal_argument_exception",
                        "[missing], [mode], [unmapped_type] or [numeric_type] on a nested sort is not supported by this node yet",
                    )));
                }
                nested_field_sort(field, !*ascending, nested, shard, index, cx)?
            }
            SortKey::GeoDistance(sort) => crate::search_sort_geo::geo_sort(sort, shard)?,
            SortKey::Script { script, ascending } => {
                let Some(cx) = cx else {
                    return Err(ShardError::bad_request(Failure::plain(
                        "illegal_argument_exception",
                        "a [_script] sort is not supported by this node yet here",
                    )));
                };
                let source = crate::dsl::queries::function_score_script::sort(cx, script)
                    .map_err(ShardError::bad_request)?;
                (
                    SortField::with_source("_script", source, !*ascending),
                    KeyKind::Script,
                )
            }
        };
        fields.push(field);
        kinds.push(kind);
    }
    Ok(Some((fields, kinds)))
}

/// `FieldSortBuilder.build` with no option but the order: missing values
/// last, whichever the order.
pub(crate) fn field_sort<S: BlobStore + 'static>(
    name: &str,
    reverse: bool,
    shard: &OpenShard<S>,
    index: &str,
) -> Result<(SortField, KeyKind), ShardError> {
    field_sort_with(name, reverse, &FieldSortOptions::default(), shard, index)
}

#[cfg(test)]
#[path = "search_sort_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "search_nested_sort_tests.rs"]
mod nested_tests;
