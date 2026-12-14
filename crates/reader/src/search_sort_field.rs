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
use crate::search_sort_missing::{Reduced, missing_long, missing_number};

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
        "text" | "match_only_text" => FieldType::Text,
        "geo_point" => FieldType::GeoPoint,
        "scaled_float" => {
            return Err(ShardError::bad_request(Failure::plain(
                "mapper_parsing_exception",
                "Field [scaling_factor] is required",
            )));
        }
        "ip" | "binary" | "wildcard" | "constant_keyword" | "flat_object" | "unsigned_long"
        | "date_nanos" | "search_as_you_type" | "token_count" | "completion" | "integer_range"
        | "long_range" | "float_range" | "double_range" | "date_range" | "ip_range"
        | "geo_shape" | "object" | "nested" | "alias" | "knn_vector" | "rank_feature"
        | "rank_features" | "join" | "percolator" => {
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
                search_analyzer: None,
                quote_analyzer: None,
                normalizer: None,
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
    if matches!(field.ty, FieldType::Unsupported(_)) {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "{} [{name}]",
            field.ty.refusal_name()
        )));
    }
    let numeric = !matches!(
        field.ty,
        FieldType::Keyword | FieldType::GeoPoint | FieldType::Ip
    );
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
        // `IpFieldType.fielddataBuilder`: the sorted-set bytes, ordered as a keyword's.
        FieldType::Ip => {
            keyword_sort(name, reverse, selector, missing).map(|(f, _)| (f, KeyKind::Ip))
        }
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
        FieldType::Int { .. } | FieldType::Long | FieldType::Date | FieldType::Boolean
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
        // `BooleanFieldType.fielddataBuilder`: the doc values 1 and 0 as longs.
        FieldType::Long | FieldType::Date | FieldType::Boolean => {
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
        | FieldType::Wildcard
        | FieldType::Unsupported(_) => Err(unsupported("this field")),
    }
}
