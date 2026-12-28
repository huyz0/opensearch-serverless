//! How each key of a sort merges across shards: the plain `SortField` and
//! `DocValueFormat` a stock 3.10.0 shard answers its coordinator with, as
//! `Lucene.writeSortField` reduces a key before writing it
//! (`SortedNumericSortField`, `SortedSetSortField`, and a custom comparator's
//! `reducedType` with its `missingValue(reverse)`, which is null for every
//! numeric source), and as
//! `MappedFieldType.docValueFormat` names its format.
//!
//! The shapes are read from the keys this reader built for the same sort, so
//! a key means here what it means to the engine; a key whose merge is not
//! modelled here (a script, a geo distance, a nested path, `_id`, a binary
//! or wildcard key, a date in a pattern format) is refused by name.

use lucene_search::top_field::{SortField, SortType};
use lucene_util::numeric_utils::{sortable_int_to_float, sortable_long_to_double};

use crate::IndexInfo as _;
use crate::SearchShard;
use crate::ShardKind;
use crate::dsl::SortKey;
use crate::dsl::sort::{FieldSortOptions, NumericType, SortMode};
use crate::failure::Failure;
use crate::mapping_types::FieldType;
use crate::search::ShardError;
use crate::search_sort::{KeyKind, sort_fields};

/// Lucene's `SortField.Type` a key merges as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeType {
    /// `SCORE`.
    Score,
    /// `DOC`.
    Doc,
    /// `STRING`: by term bytes.
    String,
    /// `INT`.
    Int,
    /// `FLOAT`.
    Float,
    /// `LONG`.
    Long,
    /// `DOUBLE`.
    Double,
}

impl MergeType {
    /// The type's ordinal in Lucene 10's `SortField.Type`.
    pub const fn ordinal(self) -> u8 {
        match self {
            Self::Score => 0,
            Self::Doc => 1,
            Self::String => 2,
            Self::Int => 3,
            Self::Float => 4,
            Self::Long => 5,
            Self::Double => 6,
        }
    }
}

/// The value a document without one sorts as, as the merge reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MergeMissing {
    /// None set: a score or doc key.
    None,
    /// An int key's.
    Int(i32),
    /// A long key's.
    Long(i64),
    /// A float key's.
    Float(f32),
    /// A double key's.
    Double(f64),
    /// `SortField.STRING_FIRST`.
    StringFirst,
    /// `SortField.STRING_LAST`.
    StringLast,
}

/// The `DocValueFormat` of a key's values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyFormat {
    /// `DocValueFormat.RAW`.
    Raw,
    /// `DocValueFormat.BOOLEAN`.
    Boolean,
    /// `DocValueFormat.IP`.
    Ip,
    /// A `date` field's default format in UTC, at millisecond resolution.
    Date,
}

/// One key as a shard answers its coordinator with it.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyShape {
    /// The field, none for a score or doc key.
    pub field: Option<String>,
    /// The type the merge compares as.
    pub ty: MergeType,
    /// The missing value.
    pub missing: MergeMissing,
    /// Whether the order is reversed.
    pub reverse: bool,
    /// The values' format.
    pub format: KeyFormat,
}

fn not_shaped(what: &str) -> ShardError {
    ShardError::bad_request(Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!("sorting by {what} is not served to a stock coordinator yet"),
    ))
}

/// The shapes of `keys`' sort on `shard` of `index`; `None` for a sort by
/// score alone, which is no sort.
///
/// # Errors
///
/// As the search refuses the sort, and a key not shaped here by name.
pub fn shapes<S: ShardKind>(
    keys: &[SortKey],
    shard: &SearchShard<S>,
    index: &str,
) -> Result<Option<Vec<KeyShape>>, ShardError> {
    let Some((fields, kinds)) = sort_fields(keys, shard, index, None)? else {
        return Ok(None);
    };
    // ALLOC: one shape a sort key, at most MAX_SORT_KEYS.
    let mut shaped = Vec::with_capacity(fields.len());
    for ((key, field), kind) in keys.iter().zip(&fields).zip(&kinds) {
        shaped.push(shape(key, field, *kind, shard)?);
    }
    Ok(Some(shaped))
}

fn shape<S: ShardKind>(
    key: &SortKey,
    field: &SortField,
    kind: KeyKind,
    shard: &SearchShard<S>,
) -> Result<KeyShape, ShardError> {
    let (name, options) = match key {
        SortKey::Score { .. } => {
            return Ok(KeyShape {
                field: None,
                ty: MergeType::Score,
                missing: MergeMissing::None,
                reverse: field.reverse,
                format: KeyFormat::Raw,
            });
        }
        SortKey::Field {
            nested: Some(_), ..
        } => return Err(not_shaped("a nested field")),
        SortKey::Field { field, options, .. } => (field.as_str(), options),
        SortKey::Script { .. } => return Err(not_shaped("a script")),
        SortKey::GeoDistance(_) => return Err(not_shaped("a geo distance")),
    };
    if field.ty == SortType::Doc {
        return Ok(KeyShape {
            field: None,
            ty: MergeType::Doc,
            missing: MergeMissing::None,
            reverse: field.reverse,
            format: KeyFormat::Raw,
        });
    }
    if name == "_id" || field.uninverted || field.nested.is_some() {
        // ALLOC: error path; one message.
        return Err(not_shaped(&format!("[{name}]")));
    }
    let mapped = shard.meta.mapping().get(name).map(|f| &f.ty);
    let format = format_of(name, mapped, options, shard)?;
    let custom = custom(field, mapped, options);
    let (ty, missing) = match (field.ty, kind) {
        (SortType::String, KeyKind::Term | KeyKind::Ip) => (
            MergeType::String,
            if field.missing == 0 {
                MergeMissing::StringFirst
            } else {
                MergeMissing::StringLast
            },
        ),
        // `XFieldComparatorSource.missingValue(reverse)` is null: a custom
        // key writes its reduced type and no missing value.
        (SortType::Long, KeyKind::Numeric) if custom => (MergeType::Long, MergeMissing::None),
        (SortType::Int, KeyKind::Numeric) if custom => (MergeType::Int, MergeMissing::None),
        (SortType::Double | SortType::Custom(_), KeyKind::Double) if custom => {
            (MergeType::Double, MergeMissing::None)
        }
        (SortType::Float | SortType::Custom(_), KeyKind::Float) if custom => {
            (MergeType::Float, MergeMissing::None)
        }
        // `NumericType.BOOLEAN` sorts as an int: its missing value is the
        // int edge the long one stands for.
        (SortType::Long, KeyKind::Numeric) if format == KeyFormat::Boolean => {
            (MergeType::Int, MergeMissing::Int(narrow(field.missing)))
        }
        (SortType::Long, KeyKind::Numeric) => (MergeType::Long, MergeMissing::Long(field.missing)),
        (SortType::Int, KeyKind::Numeric) => {
            (MergeType::Int, MergeMissing::Int(narrow(field.missing)))
        }
        (SortType::Double, KeyKind::Double) => (
            MergeType::Double,
            MergeMissing::Double(sortable_long_to_double(field.missing)),
        ),
        (SortType::Float, KeyKind::Float) => (
            MergeType::Float,
            MergeMissing::Float(sortable_int_to_float(narrow(field.missing))),
        ),
        // ALLOC: error path; one message.
        _ => return Err(not_shaped(&format!("[{name}] as it is mapped"))),
    };
    Ok(KeyShape {
        // ALLOC: one name a sort key.
        field: Some(field.field.clone()),
        ty,
        missing,
        reverse: field.reverse,
        format,
    })
}

/// Whether Java sorts the key with a custom comparator rather than a
/// `SortedNumericSortField`, as `IndexNumericFieldData.sortField` decides: a
/// field whose doc values need one (`half_float`, `scaled_float`), a mode
/// other than `min` or `max`, or a `numeric_type` other than the field's own.
fn custom(field: &SortField, mapped: Option<&FieldType>, options: &FieldSortOptions) -> bool {
    if matches!(field.ty, SortType::Custom(_)) || field.no_pruning {
        return true;
    }
    if options.mode.is_some_and(SortMode::numeric_only) {
        return true;
    }
    let Some(target) = options.numeric_type else {
        return false;
    };
    let own = match mapped {
        Some(FieldType::Long) => "long",
        Some(FieldType::Date) => "date",
        Some(FieldType::Double) => "double",
        Some(_) => "",
        None => options.unmapped_type.as_deref().unwrap_or(""),
    };
    let target = match target {
        NumericType::Long => "long",
        NumericType::Double => "double",
        NumericType::Date => "date",
        NumericType::DateNanos => "date_nanos",
    };
    own != target
}

/// An int key's missing value: the long edges stand for the int edges.
fn narrow(missing: i64) -> i32 {
    match missing {
        i64::MAX => i32::MAX,
        i64::MIN => i32::MIN,
        // ARITH: an int key's missing value is an int; clamped otherwise.
        #[allow(clippy::cast_possible_truncation)]
        other => other.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    }
}

/// `MappedFieldType.docValueFormat(null, null)` of the key's field, or of the
/// type an unmapped field is sorted as.
fn format_of<S: ShardKind>(
    name: &str,
    mapped: Option<&FieldType>,
    options: &FieldSortOptions,
    shard: &SearchShard<S>,
) -> Result<KeyFormat, ShardError> {
    let Some(ty) = mapped else {
        return Ok(match options.unmapped_type.as_deref() {
            Some("date") => KeyFormat::Date,
            Some("boolean") => KeyFormat::Boolean,
            _ => KeyFormat::Raw,
        });
    };
    Ok(match ty {
        FieldType::Date if shard.meta.mapping().pattern_date_names().contains(name) => {
            // ALLOC: error path; one message.
            return Err(not_shaped(&format!("[{name}], a date in a pattern format")));
        }
        FieldType::Date => KeyFormat::Date,
        FieldType::Boolean => KeyFormat::Boolean,
        FieldType::Ip => KeyFormat::Ip,
        FieldType::Wildcard => {
            // ALLOC: error path; one message.
            return Err(not_shaped(&format!("[{name}], a wildcard field")));
        }
        _ => KeyFormat::Raw,
    })
}

#[cfg(test)]
#[path = "search_sort_shape_tests.rs"]
mod tests;
