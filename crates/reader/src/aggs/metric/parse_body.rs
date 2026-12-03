//! A plain metric's body: `ValuesSourceAggregationBuilder.declareFields`'
//! keys and a `cardinality`'s or `extended_stats`' own, at OpenSearch 3.10.0.

use crate::aggs::metric::long_value::long_value;
use crate::aggs::metric::script_values;
use crate::aggs::metric::{CardinalityOptions, Metric};
use crate::dsl::error::DslError;
use crate::dsl::queries::function_score_script::ScriptScore;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::suggest;

/// A metric body's field, `cardinality` options, script, and its own number:
/// an `extended_stats`' `sigma` or a `median_absolute_deviation`'s
/// `compression`.
/// `compression`, and its `missing` as written.
pub(super) type MetricBody = (
    String,
    CardinalityOptions,
    Option<Box<ScriptScore>>,
    f64,
    Option<String>,
);

/// The `ObjectParser` of `metric`'s builder over its object, the parser on
/// its start: the field it names, and a `cardinality`'s options.
pub(super) fn parse_metric_body(
    p: &mut Parser<'_>,
    metric: Metric,
    name: &str,
) -> Result<MetricBody, DslError> {
    let ty = metric.name();
    let mut sigma = if metric == Metric::MedianAbsoluteDeviation {
        super::body_keys::MAD_COMPRESSION
    } else {
        crate::aggs::metric::DEFAULT_SIGMA
    };
    let keys = if metric == Metric::Cardinality {
        super::body_keys::CARDINALITY_KEYS
    } else if metric == Metric::ExtendedStats {
        super::body_keys::KEYS
    } else if metric == Metric::MedianAbsoluteDeviation {
        super::body_keys::MAD_KEYS
    } else {
        super::body_keys::VALUES_SOURCE_KEYS
    };
    let mut field: Option<String> = None;
    let mut missing: Option<String> = None;
    let mut script: Option<Box<ScriptScore>> = None;
    let mut options = CardinalityOptions::default();
    let mut key = "";
    let mut key_at = p.location();
    loop {
        let token = p.next_token();
        let kind = match token {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                key = p.text();
                key_at = p.location();
                continue;
            }
            Some(kind) => kind,
        };
        if !keys.contains(&key) {
            return Err(DslError::xcontent(
                key_at,
                // ALLOC: error path; one message.
                &format!("[{ty}] unknown field [{key}]{}", suggest(key, keys)),
                None,
            ));
        }
        if key == "script" && script_values::takes_script(metric) {
            // ALLOC: one box a script, bounded by the source's size.
            script = Some(Box::new(script_values::parse(p, kind)?));
            continue;
        }
        let accepted = match key {
            "field" | "execution_hint" => kind == Kind::String,
            // `objectText`: a number or a string; served on the metrics below.
            "missing" if metric != Metric::Cardinality => {
                matches!(kind, Kind::Number | Kind::String | Kind::Bool)
            }
            "precision_threshold" | "rehash" | "sigma" | "compression" => {
                matches!(kind, Kind::Number | Kind::String)
            }
            _ => {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "the [{ty}] aggregation's [{key}]"
                )));
            }
        };
        if !accepted {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[{ty}] {key} doesn't support values of type: {}",
                    kind.name()
                ),
                None,
            ));
        }
        match key {
            // ALLOC: one field name an aggregation, bounded by the body's recording.
            "field" => field = Some(p.text().to_owned()),
            // ALLOC: one value an aggregation, bounded by the body's recording.
            "missing" => missing = Some(p.text().to_owned()),
            // ALLOC: one hint an aggregation, bounded by the body's recording.
            "execution_hint" => options.execution_hint = Some(p.text().to_owned()),
            "sigma" => sigma = super::body_keys::sigma(p, kind, name)?,
            "compression" => sigma = super::body_keys::compression(p, kind, name)?,
            _ => {
                let failed = |cause: DslError| {
                    DslError::xcontent(
                        p.location(),
                        // ALLOC: error path; one message.
                        &format!("[{ty}] failed to parse field [{key}]"),
                        Some(cause),
                    )
                };
                let value = long_value(kind, p.text()).map_err(failed)?;
                if key == "precision_threshold" {
                    if value < 0 {
                        return Err(failed(DslError::illegal(
                            // ALLOC: error path; one message.
                            format!(
                                "[precisionThreshold] must be greater than or equal to 0. \
                                 Found [{value}] in [{name}]"
                            ),
                        )));
                    }
                    options.precision_threshold = Some(value);
                }
            }
        }
    }
    if script.is_some() {
        if field.is_some() {
            // ALLOC: error path; one message.
            return Err(DslError::unsupported(&format!(
                "the [{ty}] aggregation's [script] with a [field]"
            )));
        }
        // ALLOC: empty; a scripted aggregation reads no field.
        return Ok((String::new(), options, script, sigma, missing));
    }
    let field = field.ok_or_else(|| {
        DslError::illegal("Required one of fields [field, script], but none were specified. ")
    })?;
    Ok((field, options, None, sigma, missing))
}
