//! `weighted_avg` (`WeightedAvgAggregationBuilder`, `WeightedAvgAggregator`
//! and `InternalWeightedAvg` at OpenSearch 3.10.0): the average of a `value`
//! field's values, each counted by its document's single value of a
//! `weight` field.
//!
//! The body is `MultiValuesSourceParseHelper`'s: `value` and `weight`, each
//! a `field_config` object of `field` and `missing` (and `script`, refused
//! here), with `format` and `value_type` beside them, both refused here. A
//! field resolves as `ValuesSourceConfig.resolveUnregistered` resolves it:
//! any numeric or date field reads its values as numbers, a missing field
//! reads nothing, and a `missing` takes the column's encoding as on the
//! other numeric metrics (`missing.rs`).

use lucene_aggs::bucket_aggs::AggNode;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::metric::missing::{self, Over};
use crate::aggs::metric::resolve::{Resolved, bad_request, text_fielddata, type_name, value_kind};
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::{Format, Value};
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::suggest;
use crate::failure::Failure;
use crate::mapping::FieldType;
use crate::search::ShardError;

/// A `weighted_avg`'s `weight`: the field read and its `missing` as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeightSource {
    /// The weight's field.
    pub field: String,
    /// The weight a document without one takes; `None` when not set.
    pub missing: Option<String>,
}

const TY: &str = "weighted_avg";
const KEYS: &[&str] = &["value", "weight", "value_type", "format"];
const SOURCE_KEYS: &[&str] = &["field", "missing", "script"];

/// The `value` field, its `missing`, and the `weight` of a `weighted_avg`'s
/// body, the parser on its start.
pub(super) fn parse_body(
    p: &mut Parser<'_>,
) -> Result<(String, Option<String>, WeightSource), DslError> {
    let mut value: Option<WeightSource> = None;
    let mut weight: Option<WeightSource> = None;
    let mut key = "";
    let mut key_at = p.location();
    loop {
        let kind = match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                key = p.text();
                key_at = p.location();
                continue;
            }
            Some(kind) => kind,
        };
        if !KEYS.contains(&key) {
            return Err(DslError::xcontent(
                key_at,
                // ALLOC: error path; one message.
                &format!("[{TY}] unknown field [{key}]{}", suggest(key, KEYS)),
                None,
            ));
        }
        if !matches!(key, "value" | "weight") {
            // ALLOC: error path; one message.
            return Err(DslError::unsupported(&format!(
                "the [{TY}] aggregation's [{key}]"
            )));
        }
        if kind != Kind::StartObject {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[{TY}] {key} doesn't support values of type: {}",
                    kind.name()
                ),
                None,
            ));
        }
        let source = parse_source(p, key)?;
        if key == "value" {
            value = Some(source);
        } else {
            weight = Some(source);
        }
    }
    // Stock builds without either and fails the first segment it collects,
    // looking the source up by name.
    let found = |source: Option<WeightSource>, name: &str| {
        source.ok_or_else(|| {
            // ALLOC: error path; one message.
            DslError::illegal(format!(
                "Could not find field name [{name}] in multiValuesSource"
            ))
        })
    };
    let value = found(value, "value")?;
    let weight = found(weight, "weight")?;
    Ok((value.field, value.missing, weight))
}

/// One `field_config` object, the parser on its start, for `key`.
fn parse_source(p: &mut Parser<'_>, key: &str) -> Result<WeightSource, DslError> {
    let failed = |at, cause: DslError| {
        DslError::xcontent(
            at,
            // ALLOC: error path; one message.
            &format!("[{TY}] failed to parse field [{key}]"),
            Some(cause),
        )
    };
    let mut field: Option<String> = None;
    let mut missing: Option<String> = None;
    let mut inner = "";
    let mut inner_at = p.location();
    loop {
        let kind = match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                inner = p.text();
                inner_at = p.location();
                continue;
            }
            Some(kind) => kind,
        };
        if !SOURCE_KEYS.contains(&inner) {
            let unknown = DslError::xcontent(
                inner_at,
                // ALLOC: error path; one message.
                &format!(
                    "[field_config] unknown field [{inner}]{}",
                    suggest(inner, SOURCE_KEYS)
                ),
                None,
            );
            return Err(failed(p.location(), unknown));
        }
        let accepted = match inner {
            "field" => kind == Kind::String,
            // `objectText`: any value.
            "missing" => matches!(kind, Kind::Number | Kind::String | Kind::Bool),
            _ => {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "the [{TY}] aggregation's [{key}.{inner}]"
                )));
            }
        };
        if !accepted {
            let wrong = DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[field_config] {inner} doesn't support values of type: {}",
                    kind.name()
                ),
                None,
            );
            return Err(failed(p.location(), wrong));
        }
        // ALLOC: one field name or value a source, bounded by the body's recording.
        let text = p.text().to_owned();
        if inner == "field" {
            field = Some(text);
        } else {
            missing = Some(text);
        }
    }
    match field.filter(|f| !f.is_empty()) {
        Some(field) => Ok(WeightSource { field, missing }),
        None => Err(failed(
            p.location(),
            DslError::illegal(
                "[field] and [script] cannot both be null.  Please specify one or the other.",
            ),
        )),
    }
}

/// The weight of `agg` as an aggregation of its own over the weight field,
/// for the field checks and encodings the value side shares.
fn weight_side(agg: &MetricAgg) -> MetricAgg {
    let mut side = MetricAgg::new(&agg.name, Metric::WeightedAvg, "");
    if let Some(w) = agg.weight.as_deref() {
        // ALLOC: one field name and value, bounded by the request's.
        side.field.clone_from(&w.field);
        side.missing.clone_from(&w.missing);
    }
    side
}

/// Resolves `agg`'s value and weight fields in `shard`'s mapping: a number
/// shown raw when both are mapped, nothing when either is not.
pub(crate) fn resolve<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
) -> Result<Resolved, ShardError> {
    let value = mapped(agg, shard)?;
    let weight = mapped(&weight_side(agg), shard)?;
    Ok(if value && weight {
        Resolved::Numeric(Format::Raw)
    } else {
        Resolved::Unmapped
    })
}

/// Whether `side`'s field is mapped, once it is one `weighted_avg` reads.
fn mapped<S: BlobStore + 'static>(
    side: &MetricAgg,
    shard: &OpenShard<S>,
) -> Result<bool, ShardError> {
    let Some(field) = shard.meta.mapping.get(&side.field) else {
        missing::check(side, Over::Unmapped)?;
        return Ok(false);
    };
    match &field.ty {
        FieldType::Int { .. }
        | FieldType::Long
        | FieldType::Date
        | FieldType::Float
        | FieldType::Double
        | FieldType::HalfFloat
        | FieldType::Scaled(_) => {}
        FieldType::Text => return Err(text_fielddata(&side.field)),
        other => {
            return Err(bad_request(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "Field [{}] of type [{}] is not supported for aggregation [{TY}]",
                    side.field,
                    type_name(other)
                ),
            )));
        }
    }
    if !field.doc_values {
        return Err(bad_request(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "Can't load fielddata on [{}] because fielddata is unsupported on fields of type \
                 [{}]. Use doc values instead.",
                side.field,
                type_name(&field.ty)
            ),
        )));
    }
    missing::check(side, Over::Field(&field.ty))?;
    Ok(true)
}

/// The engine's node for `agg`, once [`resolve`] found both fields.
pub(crate) fn node<S: BlobStore + 'static>(agg: &MetricAgg, shard: &OpenShard<S>) -> AggNode {
    let side = weight_side(agg);
    let (kind, weight_kind) = (value_kind(agg, shard), value_kind(&side, shard));
    AggNode::WeightedAvg {
        missing: missing::encoded(agg, kind),
        // ALLOC: one field name an aggregation, bounded by the request's.
        field: agg.field.clone(),
        kind,
        weight_missing: missing::encoded(&side, weight_kind),
        weight: side.field,
        weight_kind,
    }
}

/// The value of one owning bucket from the engine's `(sum, weight)`.
pub(crate) fn value_of(sums: Option<&(f64, f64)>) -> Value {
    let &(sum, weight) = sums.unwrap_or(&(0.0, 0.0));
    Value::WeightedAvg { sum, weight }
}

/// The average `InternalWeightedAvg.value()` gives: NaN of no weight.
pub(crate) fn average(sum: f64, weight: f64) -> f64 {
    sum / weight
}

#[cfg(test)]
#[path = "weighted_tests.rs"]
mod tests;
