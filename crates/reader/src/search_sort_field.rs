//! One field sort key: `FieldSortBuilder.build` at OpenSearch 3.10.0, with
//! its `missing`, `mode`, `unmapped_type` and `numeric_type` options, over
//! `IndexFieldData.sortField` and `XFieldComparatorSource.missingObject`
//! (server/src/main/java/org/opensearch/index/fielddata/).

use std::sync::Arc;

use lucene_search::top_field::{HalfFloatSort, ScaledFloatSort, Selector, SortField, SortType};
use lucene_util::numeric_utils::{double_to_sortable_long, float_to_sortable_int};
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::dsl::sort::{FieldSortOptions, Missing, NumericType, SortMode};
use crate::failure::{Failure, Meta};
use crate::mapping::{Field, FieldType};
use crate::search::ShardError;
use crate::search_sort::KeyKind;

/// `QueryShardException`, with the index it was thrown for.
fn shard_exception<S: BlobStore + 'static>(
    reason: String,
    shard: &OpenShard<S>,
    index: &str,
) -> ShardError {
    ShardError::bad_request(
        Failure::opensearch("query_shard_exception", reason)
            // ALLOC: error path; the index name.
            .with_meta("index", Meta::Str(index.to_owned()))
            // ALLOC: error path; the index uuid.
            .with_meta("index_uuid", Meta::Str(shard.meta.uuid.clone())),
    )
}

fn unsupported(what: &str) -> ShardError {
    ShardError::bad_request(Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!("sorting on {what} is not supported by this node yet"),
    ))
}

/// `MapperService.unmappedFieldType`: the field a type gives an index that
/// does not map the sort's field. Its doc values are absent, so every
/// document sorts as missing; only the type's comparator matters.
fn unmapped_field(ty: &str) -> Result<FieldType, ShardError> {
    Ok(match ty {
        // `string` is read as `keyword`, with a deprecation warning.
        "keyword" | "string" => FieldType::Keyword,
        "long" | "date" => FieldType::Long,
        // A boolean's field data is numeric, sorted as ints
        // (`IndexNumericFieldData.NumericType.BOOLEAN`).
        "boolean" => FieldType::Int {
            name: "boolean",
            min: 0,
            max: 1,
        },
        "integer" => FieldType::Int {
            name: "integer",
            min: i64::from(i32::MIN),
            max: i64::from(i32::MAX),
        },
        "short" => FieldType::Int {
            name: "short",
            min: i64::from(i16::MIN),
            max: i64::from(i16::MAX),
        },
        "byte" => FieldType::Int {
            name: "byte",
            min: i64::from(i8::MIN),
            max: i64::from(i8::MAX),
        },
        "double" => FieldType::Double,
        "float" => FieldType::Float,
        "half_float" => FieldType::HalfFloat,
        "text" => FieldType::Text,
        "geo_point" => FieldType::GeoPoint,
        "scaled_float" => {
            return Err(ShardError::bad_request(Failure::plain(
                "mapper_parsing_exception",
                "Field [scaling_factor] is required",
            )));
        }
        "ip" | "binary" | "wildcard" | "constant_keyword" | "flat_object" | "unsigned_long"
        | "date_nanos" | "match_only_text" | "search_as_you_type" | "token_count"
        | "completion" | "integer_range" | "long_range" | "float_range" | "double_range"
        | "date_range" | "ip_range" | "geo_shape" | "object" | "nested" | "alias"
        | "knn_vector" | "rank_feature" | "rank_features" | "join" | "percolator" => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!("an [unmapped_type] of [{ty}]")));
        }
        other => {
            return Err(ShardError::bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!("No mapper found for type [{other}]"),
            )));
        }
    })
}

/// `NumberFormatException` as Java's `parseInt`, `parseLong` and
/// `parseDouble` throw it.
fn number_format(text: &str) -> ShardError {
    // ALLOC: error path; one message.
    let reason = format!("For input string: \"{text}\"");
    ShardError::bad_request(Failure::plain("number_format_exception", reason))
}

/// `NumberFormatException` as `Double.parseDouble` throws it: blank text,
/// once trimmed, is an "empty String".
fn double_format(text: &str) -> ShardError {
    if text.trim().is_empty() {
        return ShardError::bad_request(Failure::plain("number_format_exception", "empty String"));
    }
    number_format(text)
}

/// `Number.intValue()` of a number the parser read, whose long value is
/// `long`: an integer's low 32 bits, a decimal truncated and saturated.
fn number_int(text: &str, long: i64) -> i32 {
    // ARITH: the two Java narrowings, wrapping and saturating.
    #[allow(clippy::cast_possible_truncation)]
    if text.contains(['.', 'e', 'E']) {
        text.parse::<f64>().map_or(0, |v| v as i32)
    } else {
        long as i32
    }
}

/// `Long.parseLong` / `Integer.parseInt`: an optional sign and digits.
fn java_parse_integer(text: &str) -> Option<i64> {
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// `Number.longValue()` of a number the parser read: an integer's low 64
/// bits, a decimal truncated (and saturated, as a Java cast is).
fn number_long(text: &str) -> Option<i64> {
    if let Ok(v) = text.parse::<i64>() {
        return Some(v);
    }
    if !text.contains(['.', 'e', 'E']) {
        // ARITH: a `BigInteger`'s low 64 bits, as `longValue()` keeps them.
        #[allow(clippy::cast_possible_truncation)]
        return text.parse::<i128>().ok().map(|v| v as i64);
    }
    // A Java cast of a double to a long saturates, as Rust's does.
    #[allow(clippy::cast_possible_truncation)]
    text.parse::<f64>().ok().map(|v| v as i64)
}

/// How a key reads its values: `IndexFieldData.XFieldComparatorSource.reducedType`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reduced {
    Int,
    Long,
    Float,
    Double,
}

/// `missingObject(missingValue, reversed)` for a numeric key, in the
/// reduced type's own encoding: an int or a long as itself, a float or a
/// double as its bits.
fn missing_number(
    missing: Option<&Missing>,
    reverse: bool,
    ty: Reduced,
) -> Result<f64, ShardError> {
    let edge = match missing {
        None | Some(Missing::Last) => Some(false),
        Some(Missing::First) => Some(true),
        _ => None,
    };
    if let Some(first) = edge {
        let min = first ^ reverse;
        return Ok(match (ty, min) {
            (Reduced::Int, true) => f64::from(i32::MIN),
            (Reduced::Int, false) => f64::from(i32::MAX),
            // The long edges are not doubles: the caller reads them back.
            (Reduced::Long, true) => f64::NEG_INFINITY,
            (Reduced::Long, false) => f64::INFINITY,
            (_, true) => f64::NEG_INFINITY,
            (_, false) => f64::INFINITY,
        });
    }
    let (text, number) = match missing {
        Some(Missing::Number(t)) => (t.as_str(), true),
        Some(Missing::Text(t)) => (t.as_str(), false),
        _ => unreachable!("the edges returned above"),
    };
    match ty {
        Reduced::Int | Reduced::Long => {
            let v = if number {
                number_long(text)
            } else {
                java_parse_integer(text)
            }
            .ok_or_else(|| number_format(text))?;
            // ARITH: `intValue()` keeps the low 32 bits; `parseInt` refuses a
            // value out of range. A long is read back by `missing_long`.
            #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
            Ok(match ty {
                Reduced::Int if number => f64::from(number_int(text, v)),
                Reduced::Int => f64::from(i32::try_from(v).map_err(|_| number_format(text))?),
                _ => v as f64,
            })
        }
        Reduced::Float | Reduced::Double => {
            let parsed = if number {
                text.parse::<f64>().ok()
            } else {
                oss_doc::mapping::java_parse_double(text)
            };
            parsed.ok_or_else(|| double_format(text))
        }
    }
}

/// The long a long key's missing value is: the edges exactly.
fn missing_long(missing: Option<&Missing>, reverse: bool) -> Result<i64, ShardError> {
    if let Some(Missing::Number(t) | Missing::Text(t)) = missing {
        let number = matches!(missing, Some(Missing::Number(_)));
        let v = if number {
            number_long(t)
        } else {
            java_parse_integer(t)
        };
        return v.ok_or_else(|| number_format(t));
    }
    let v = missing_number(missing, reverse, Reduced::Long)?;
    Ok(if v < 0.0 { i64::MIN } else { i64::MAX })
}

/// `localSortMode`: the named mode, else the least value ascending and the
/// greatest descending.
fn selector(mode: Option<SortMode>, reverse: bool) -> Selector {
    match mode {
        Some(SortMode::Min) => Selector::Min,
        Some(SortMode::Max) => Selector::Max,
        Some(SortMode::Sum) => Selector::Sum,
        Some(SortMode::Avg) => Selector::Avg,
        Some(SortMode::Median) => Selector::Median,
        None if reverse => Selector::Max,
        None => Selector::Min,
    }
}

/// `FieldSortBuilder.build` for the field `name`.
pub(crate) fn field_sort_with<S: BlobStore + 'static>(
    name: &str,
    reverse: bool,
    options: &FieldSortOptions,
    shard: &OpenShard<S>,
    index: &str,
) -> Result<(SortField, KeyKind), ShardError> {
    if name == "_doc" {
        let mut f = SortField::doc();
        f.reverse = reverse;
        return Ok((f, KeyKind::Numeric));
    }
    if name == "_seq_no" {
        // A long field: `mode` and `numeric_type` apply as to any long.
        let selector = selector(options.mode, reverse);
        return numeric_sort(&FieldType::Long, name, reverse, selector, options);
    }
    let unmapped;
    let (field, sort_name): (&Field, String) = match shard.meta.mapping.get(name) {
        // ALLOC: one name a sort key.
        Some(field) => (field, name.to_owned()),
        None => {
            let Some(ty) = &options.unmapped_type else {
                return Err(shard_exception(
                    // ALLOC: error path; one message.
                    format!("No mapping found for [{name}] in order to sort on"),
                    shard,
                    index,
                ));
            };
            unmapped = Field {
                ty: unmapped_field(ty)?,
                analyzer: None,
                indexed: true,
                doc_values: true,
                knn: None,
                rank_feature: None,
                fetch: crate::mapping::Fetch::default(),
            };
            // ALLOC: one name a sort key.
            (
                &unmapped,
                format!(
                    "__anonymous_{}",
                    if ty == "string" { "keyword" } else { ty }
                ),
            )
        }
    };
    typed_sort(field, &sort_name, reverse, options, shard, index)
}

/// The key over `field`, named `name`, by its type.
fn typed_sort<S: BlobStore + 'static>(
    field: &Field,
    name: &str,
    reverse: bool,
    options: &FieldSortOptions,
    shard: &OpenShard<S>,
    index: &str,
) -> Result<(SortField, KeyKind), ShardError> {
    if matches!(field.ty, FieldType::Text) {
        return Err(ShardError::bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "Text fields are not optimised for operations that require per-document field \
                 data like aggregations and sorting, so these operations are disabled by default. \
                 Please use a keyword field instead. Alternatively, set fielddata=true on [{name}] \
                 in order to load field data by uninverting the inverted index. Note that this can \
                 use significant memory."
            ),
        )));
    }
    if !field.doc_values {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "the field [{name}] without doc values"
        )));
    }
    if matches!(field.ty, FieldType::Unsupported(_) | FieldType::Ip) {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "{} [{name}]",
            field.ty.refusal_name()
        )));
    }
    let numeric = !matches!(field.ty, FieldType::Keyword | FieldType::GeoPoint);
    if !numeric && options.mode.is_some_and(SortMode::numeric_only) {
        return Err(shard_exception(
            // ALLOC: error path; one message.
            "we only support AVG, MEDIAN and SUM on number based fields".to_owned(),
            shard,
            index,
        ));
    }
    if let (false, Some(_)) = (numeric, options.numeric_type) {
        return Err(shard_exception(
            // ALLOC: error path; one message.
            format!(
                "[numeric_type] option cannot be set on a non-numeric field, got {}",
                crate::mapping_types::type_name(&field.ty)
            ),
            shard,
            index,
        ));
    }
    let selector = selector(options.mode, reverse);
    let missing = options.missing.as_ref();
    match &field.ty {
        FieldType::Keyword => keyword_sort(name, reverse, selector, missing),
        FieldType::GeoPoint => Err(ShardError::bad_request(Failure::plain(
            "illegal_argument_exception",
            "can't sort on geo_point field without using specific sorting feature, like \
             geo_distance",
        ))),
        ty => numeric_sort(ty, name, reverse, selector, options),
    }
}

/// `BytesRefFieldComparatorSource`: missing values first or last; another
/// missing value is not served.
fn keyword_sort(
    name: &str,
    reverse: bool,
    selector: Selector,
    missing: Option<&Missing>,
) -> Result<(SortField, KeyKind), ShardError> {
    let last = match missing {
        None | Some(Missing::Last) => true,
        Some(Missing::First) => false,
        Some(_) => return Err(unsupported("a keyword with a [missing] value")),
    };
    let mut f = SortField::string(name, reverse);
    f.selector = match selector {
        Selector::Max => Selector::Max,
        _ => Selector::Min,
    };
    f.missing = i64::from(last ^ reverse);
    Ok((f, KeyKind::Term))
}

/// A numeric field's key, as its own type or as `numeric_type` casts it.
fn numeric_sort(
    ty: &FieldType,
    name: &str,
    reverse: bool,
    selector: Selector,
    options: &FieldSortOptions,
) -> Result<(SortField, KeyKind), ShardError> {
    let missing = options.missing.as_ref();
    let integral = matches!(
        ty,
        FieldType::Int { .. } | FieldType::Long | FieldType::Date
    );
    let cast = |target: NumericType| {
        // ALLOC: error path; one message.
        unsupported(&format!("[{name}] as [numeric_type] [{}]", target.name()))
    };
    match options.numeric_type {
        Some(t @ NumericType::DateNanos) => return Err(cast(t)),
        Some(NumericType::Double) if integral => {
            // `DoubleValuesComparatorSource` over long values: each one as a double.
            let source = ScaledFloatSort {
                selector,
                missing: missing_number(missing, reverse, Reduced::Double)?,
                inverse: 1.0,
            };
            let mut f = SortField::with_source(name, Arc::new(source), reverse);
            f.no_pruning = true;
            return Ok((f, KeyKind::Double));
        }
        Some(NumericType::Long | NumericType::Date) if matches!(ty, FieldType::Int { .. }) => {
            // `LongValuesComparatorSource` over int values: the same numbers as longs.
            let mut f = SortField::numeric(name, SortType::Long, reverse);
            f.selector = selector;
            f.missing = missing_long(missing, reverse)?;
            f.no_pruning = true;
            return Ok((f, KeyKind::Numeric));
        }
        Some(NumericType::Long | NumericType::Date) if integral => {}
        Some(NumericType::Double) if matches!(ty, FieldType::Double | FieldType::Scaled(_)) => {}
        Some(t) => return Err(cast(t)),
        None => {}
    }
    match ty {
        FieldType::Int { .. } => {
            let mut f = SortField::numeric(name, SortType::Int, reverse);
            f.selector = selector;
            // ARITH: an int's missing value is an int.
            #[allow(clippy::cast_possible_truncation)]
            {
                f.missing = missing_number(missing, reverse, Reduced::Int)? as i64;
            }
            Ok((f, KeyKind::Numeric))
        }
        FieldType::Long | FieldType::Date => {
            let mut f = SortField::numeric(name, SortType::Long, reverse);
            f.selector = selector;
            f.missing = missing_long(missing, reverse)?;
            Ok((f, KeyKind::Numeric))
        }
        FieldType::Double => {
            let mut f = SortField::numeric(name, SortType::Double, reverse);
            f.selector = selector;
            f.missing = double_to_sortable_long(missing_number(missing, reverse, Reduced::Double)?);
            Ok((f, KeyKind::Double))
        }
        FieldType::Float => {
            let mut f = SortField::numeric(name, SortType::Float, reverse);
            f.selector = selector;
            // ARITH: `parseFloat`'s value, rounded from the double.
            #[allow(clippy::cast_possible_truncation)]
            let v = missing_number(missing, reverse, Reduced::Float)? as f32;
            f.missing = i64::from(float_to_sortable_int(v));
            Ok((f, KeyKind::Float))
        }
        FieldType::Scaled(bits) => {
            // `ScaledFloatFieldMapper`'s comparator: the scaled values as doubles.
            let source = ScaledFloatSort {
                selector,
                missing: missing_number(missing, reverse, Reduced::Double)?,
                inverse: 1.0 / f64::from_bits(*bits),
            };
            Ok((
                SortField::with_source(name, Arc::new(source), reverse),
                KeyKind::Double,
            ))
        }
        FieldType::HalfFloat => {
            // `HalfFloatValuesComparatorSource`: a hit's key is a float.
            // ARITH: `parseFloat`'s value, rounded from the double.
            #[allow(clippy::cast_possible_truncation)]
            let missing = missing_number(missing, reverse, Reduced::Float)? as f32;
            let f = SortField::with_source(
                name,
                Arc::new(HalfFloatSort { selector, missing }),
                reverse,
            );
            Ok((f, KeyKind::Float))
        }
        // Refused by the caller.
        FieldType::Keyword
        | FieldType::GeoPoint
        | FieldType::Ip
        | FieldType::Text
        | FieldType::Unsupported(_) => Err(unsupported("this field")),
    }
}
