//! The parts of `SearchSourceBuilder` that shape the hits a search returns:
//! `sort`, `highlight`, `stored_fields` and `docvalue_fields`, read and
//! written in the 3.10.0 layout.
//!
//! The forwarded shard search refuses them by name; a reader that asks for
//! them ([`super::Source::read_with`]) gets them here. What these parts may
//! hold that is not ported (a nested sort, a script or geo-distance sort,
//! highlighter `options`) is refused by name.
//!
//! Ported from 3.10.0's `FieldAndFormat`, `StoredFieldsContext`,
//! `AbstractHighlighterBuilder`, `HighlightBuilder` (and its `Field`),
//! `FieldSortBuilder` and `ScoreSortBuilder` (stream constructors and
//! `writeTo`).

use super::Refusal;
use super::query::{self, Budget, Node, Value};
use crate::error::WireError;
use crate::stream::Input;

/// The most items a list reserves ahead of what it has decoded: a declared
/// count is checked only against the bytes left.
const PREALLOC: usize = 16;

/// A list's starting capacity for `count` declared items.
fn preallocated<T>(count: usize) -> Vec<T> {
    // ALLOC: at most PREALLOC items; the list grows with what is decoded.
    Vec::with_capacity(count.min(PREALLOC))
}

/// The hit-shaping parts of a source. `None` is a part the request did not
/// set, as Java's null.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HitOptions {
    /// `docvalue_fields`.
    pub docvalue_fields: Option<Vec<FieldAndFormat>>,
    /// `stored_fields`.
    pub stored_fields: Option<StoredFields>,
    /// `highlight`.
    pub highlight: Option<Highlight>,
    /// `sort`, in request order.
    pub sort: Option<Vec<Sort>>,
}

/// `FieldAndFormat`: a field and the format its values are returned in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldAndFormat {
    /// The field, or a pattern.
    pub field: String,
    /// The format, if set.
    pub format: Option<String>,
}

/// `StoredFieldsContext`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFields {
    /// The fields to load, or `None` for `_none_` (no stored field, and no
    /// `_source` or metadata either).
    pub fields: Option<Vec<String>>,
}

/// `SortOrder`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortOrder {
    /// `asc`.
    Asc,
    /// `desc`.
    Desc,
}

/// `SortMode`: which of a multi-valued field's values a document sorts by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortMode {
    /// `min`.
    Min,
    /// `max`.
    Max,
    /// `sum`.
    Sum,
    /// `avg`.
    Avg,
    /// `median`.
    Median,
}

/// One sort of a search.
#[derive(Debug, Clone, PartialEq)]
pub enum Sort {
    /// `field_sort`: by a field, `_doc` or `_id`.
    Field(FieldSort),
    /// `_score`.
    Score(SortOrder),
}

/// `FieldSortBuilder` without nested sorting.
#[derive(Debug, Clone, PartialEq)]
pub struct FieldSort {
    /// The field.
    pub field: String,
    /// `missing`: `_last`, `_first`, a value, or [`Value::Null`] for unset.
    pub missing: Value,
    /// The order.
    pub order: Option<SortOrder>,
    /// The mode.
    pub mode: Option<SortMode>,
    /// `unmapped_type`.
    pub unmapped_type: Option<String>,
    /// `numeric_type`.
    pub numeric_type: Option<String>,
}

/// `HighlightBuilder.Order`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HighlightOrder {
    /// `none`.
    None,
    /// `score`.
    Score,
}

/// `HighlightBuilder.BoundaryScannerType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoundaryScanner {
    /// `chars`.
    Chars,
    /// `word`.
    Word,
    /// `sentence`.
    Sentence,
}

/// What `AbstractHighlighterBuilder` holds, for the whole highlight and for
/// each field. `None` is unset (inherited, or the default).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HighlightOptions {
    /// `pre_tags`.
    pub pre_tags: Option<Vec<String>>,
    /// `post_tags`.
    pub post_tags: Option<Vec<String>>,
    /// `fragment_size`.
    pub fragment_size: Option<i32>,
    /// `number_of_fragments`.
    pub number_of_fragments: Option<i32>,
    /// `type`.
    pub highlighter_type: Option<String>,
    /// `fragmenter`.
    pub fragmenter: Option<String>,
    /// `highlight_query`.
    pub query: Option<Box<Node>>,
    /// `order`.
    pub order: Option<HighlightOrder>,
    /// `highlight_filter`.
    pub highlight_filter: Option<bool>,
    /// `force_source`.
    pub force_source: Option<bool>,
    /// `boundary_scanner`.
    pub boundary_scanner: Option<BoundaryScanner>,
    /// `boundary_max_scan`.
    pub boundary_max_scan: Option<i32>,
    /// `boundary_chars`.
    pub boundary_chars: Option<String>,
    /// `boundary_scanner_locale`, as a language tag.
    pub boundary_scanner_locale: Option<String>,
    /// `no_match_size`.
    pub no_match_size: Option<i32>,
    /// `phrase_limit`.
    pub phrase_limit: Option<i32>,
    /// `require_field_match`.
    pub require_field_match: Option<bool>,
    /// `max_analyzer_offset`.
    pub max_analyzer_offset: Option<i32>,
}

/// `HighlightBuilder`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Highlight {
    /// The options every field inherits.
    pub options: HighlightOptions,
    /// `encoder`.
    pub encoder: Option<String>,
    /// Whether the fields keep request order.
    pub explicit_field_order: bool,
    /// The fields, in request order.
    pub fields: Vec<HighlightField>,
}

/// `HighlightBuilder.Field`.
#[derive(Debug, Clone, PartialEq)]
pub struct HighlightField {
    /// The field's own options.
    pub options: HighlightOptions,
    /// The field, or a pattern.
    pub name: String,
    /// `fragment_offset`, -1 for unset.
    pub fragment_offset: i32,
    /// `matched_fields`.
    pub matched_fields: Option<Vec<String>>,
}

/// One optional part: its present flag, then its body when `wide`; present
/// and not `wide` is refused by `what`.
pub(super) fn part<T>(
    input: &mut Input<'_>,
    wide: bool,
    what: &'static str,
    budget: &mut Budget,
    read: fn(&mut Input<'_>, &mut Budget) -> Result<T, Refusal>,
) -> Result<Option<T>, Refusal> {
    if !input.bool(what)? {
        return Ok(None);
    }
    if !wide {
        return Err(Refusal::Unsupported(what));
    }
    read(input, budget).map(Some)
}

/// `readList(FieldAndFormat::new)`.
pub(super) fn docvalue_fields(
    input: &mut Input<'_>,
    budget: &mut Budget,
) -> Result<Vec<FieldAndFormat>, Refusal> {
    let count = input.count(2, "docvalue_fields")?;
    budget.items(count)?;
    let mut out = preallocated(count);
    for _ in 0..count {
        let field = input.string("a docvalue field")?;
        let format = input.optional_string("a docvalue format")?;
        out.push(FieldAndFormat { field, format });
    }
    Ok(out)
}

/// `StoredFieldsContext(StreamInput)`: the names are a generic list of
/// strings.
pub(super) fn stored_fields(
    input: &mut Input<'_>,
    budget: &mut Budget,
) -> Result<StoredFields, Refusal> {
    if !input.bool("stored_fields fetch")? {
        return Ok(StoredFields { fields: None });
    }
    if input.byte("stored_fields list")? != 7 {
        return Err(WireError::malformed("stored_fields", "a generic list").into());
    }
    let count = input.count(2, "stored_fields")?;
    budget.items(count)?;
    let mut fields = preallocated(count);
    for _ in 0..count {
        if input.byte("a stored field tag")? != 0 {
            return Err(WireError::malformed("stored_fields", "a list of strings").into());
        }
        fields.push(input.string("a stored field")?);
    }
    Ok(StoredFields {
        fields: Some(fields),
    })
}

fn ordinal(input: &mut Input<'_>, what: &'static str, count: i32) -> Result<i32, Refusal> {
    let ordinal = input.vint(what)?;
    if !(0..count).contains(&ordinal) {
        return Err(WireError::malformed(what, "an enum ordinal").into());
    }
    Ok(ordinal)
}

fn sort_order(input: &mut Input<'_>) -> Result<SortOrder, Refusal> {
    Ok(match ordinal(input, "a sort order", 2)? {
        0 => SortOrder::Asc,
        _ => SortOrder::Desc,
    })
}

/// `readNamedWriteable(SortBuilder.class)` for each of a declared count.
pub(super) fn sorts(input: &mut Input<'_>, budget: &mut Budget) -> Result<Vec<Sort>, Refusal> {
    let count = input.count(2, "sort")?;
    budget.items(count)?;
    let mut out = preallocated(count);
    for _ in 0..count {
        let name = input.string("a sort name")?;
        out.push(match name.as_str() {
            "field_sort" => Sort::Field(field_sort(input, budget)?),
            "_score" => Sort::Score(sort_order(input)?),
            "_geo_distance" => return Err(Refusal::Unsupported("sort [_geo_distance]")),
            "_script" => return Err(Refusal::Unsupported("sort [_script]")),
            "_shard_doc" => return Err(Refusal::Unsupported("sort [_shard_doc]")),
            // A plugin's sort carries no length, so it cannot be skipped.
            _ => return Err(Refusal::Unsupported("sort of an unknown kind")),
        });
    }
    Ok(out)
}

fn field_sort(input: &mut Input<'_>, _: &mut Budget) -> Result<FieldSort, Refusal> {
    let field = input.string("a sort field")?;
    if input.bool("sort nested_filter")? {
        return Err(Refusal::Unsupported("sort nested_filter"));
    }
    if input.bool("sort nested_path")? {
        return Err(Refusal::Unsupported("sort nested_path"));
    }
    let missing = query::value(input)?;
    let order = if input.bool("a sort order")? {
        Some(sort_order(input)?)
    } else {
        None
    };
    let mode = if input.bool("a sort mode")? {
        Some(match ordinal(input, "a sort mode", 5)? {
            0 => SortMode::Min,
            1 => SortMode::Max,
            2 => SortMode::Sum,
            3 => SortMode::Avg,
            _ => SortMode::Median,
        })
    } else {
        None
    };
    let unmapped_type = input.optional_string("sort unmapped_type")?;
    if input.bool("sort nested")? {
        return Err(Refusal::Unsupported("sort nested"));
    }
    let numeric_type = input.optional_string("sort numeric_type")?;
    Ok(FieldSort {
        field,
        missing,
        order,
        mode,
        unmapped_type,
        numeric_type,
    })
}

fn optional_vint(input: &mut Input<'_>, what: &'static str) -> Result<Option<i32>, Refusal> {
    Ok(if input.bool(what)? {
        Some(input.vint(what)?)
    } else {
        None
    })
}

fn optional_bool(input: &mut Input<'_>, what: &'static str) -> Result<Option<bool>, Refusal> {
    match input.byte(what)? {
        0 => Ok(Some(false)),
        1 => Ok(Some(true)),
        2 => Ok(None),
        _ => Err(WireError::malformed(what, "an optional boolean is 0, 1 or 2").into()),
    }
}

/// `readOptionalStringArray`, each string spending one item.
fn optional_strings(
    input: &mut Input<'_>,
    what: &'static str,
    budget: &mut Budget,
) -> Result<Option<Vec<String>>, Refusal> {
    if !input.bool(what)? {
        return Ok(None);
    }
    let count = input.count(1, what)?;
    budget.items(count)?;
    let mut out = preallocated(count);
    for _ in 0..count {
        out.push(input.string(what)?);
    }
    Ok(Some(out))
}

/// `AbstractHighlighterBuilder(StreamInput)`.
fn options(input: &mut Input<'_>, budget: &mut Budget) -> Result<HighlightOptions, Refusal> {
    let pre_tags = optional_strings(input, "highlight pre_tags", budget)?;
    let post_tags = optional_strings(input, "highlight post_tags", budget)?;
    let fragment_size = optional_vint(input, "highlight fragment_size")?;
    let number_of_fragments = optional_vint(input, "highlight number_of_fragments")?;
    let highlighter_type = input.optional_string("highlight type")?;
    let fragmenter = input.optional_string("highlight fragmenter")?;
    let query = if input.bool("highlight_query")? {
        // ALLOC: one query, spending the search's clause budget.
        Some(Box::new(query::node(input, budget)?))
    } else {
        None
    };
    let order = if input.bool("highlight order")? {
        Some(match ordinal(input, "highlight order", 2)? {
            0 => HighlightOrder::None,
            _ => HighlightOrder::Score,
        })
    } else {
        None
    };
    let highlight_filter = optional_bool(input, "highlight_filter")?;
    let force_source = optional_bool(input, "highlight force_source")?;
    let boundary_scanner = if input.bool("highlight boundary_scanner")? {
        Some(match ordinal(input, "highlight boundary_scanner", 3)? {
            0 => BoundaryScanner::Chars,
            1 => BoundaryScanner::Word,
            _ => BoundaryScanner::Sentence,
        })
    } else {
        None
    };
    let boundary_max_scan = optional_vint(input, "highlight boundary_max_scan")?;
    let boundary_chars = input.optional_string("highlight boundary_chars")?;
    let boundary_scanner_locale = input.optional_string("highlight boundary_scanner_locale")?;
    let no_match_size = optional_vint(input, "highlight no_match_size")?;
    let phrase_limit = optional_vint(input, "highlight phrase_limit")?;
    if input.bool("highlight options")? {
        return Err(Refusal::Unsupported("highlight options"));
    }
    let require_field_match = optional_bool(input, "highlight require_field_match")?;
    let max_analyzer_offset = optional_vint(input, "highlight max_analyzer_offset")?;
    Ok(HighlightOptions {
        pre_tags,
        post_tags,
        fragment_size,
        number_of_fragments,
        highlighter_type,
        fragmenter,
        query,
        order,
        highlight_filter,
        force_source,
        boundary_scanner,
        boundary_max_scan,
        boundary_chars,
        boundary_scanner_locale,
        no_match_size,
        phrase_limit,
        require_field_match,
        max_analyzer_offset,
    })
}

/// `HighlightBuilder(StreamInput)`.
pub(super) fn highlight(input: &mut Input<'_>, budget: &mut Budget) -> Result<Highlight, Refusal> {
    let options = options(input, budget)?;
    let encoder = input.optional_string("highlight encoder")?;
    let explicit_field_order = input.bool("highlight explicit order")?;
    // A field is at least its 19 option flags, a name, an offset and a flag.
    let count = input.count(22, "highlight fields")?;
    budget.items(count)?;
    let mut fields = preallocated(count);
    for _ in 0..count {
        let options = self::options(input, budget)?;
        let name = input.string("a highlight field")?;
        let fragment_offset = input.vint("highlight fragment_offset")?;
        let matched_fields = optional_strings(input, "highlight matched_fields", budget)?;
        fields.push(HighlightField {
            options,
            name,
            fragment_offset,
            matched_fields,
        });
    }
    Ok(Highlight {
        options,
        encoder,
        explicit_field_order,
        fields,
    })
}

mod write;

#[cfg(test)]
mod tests;
