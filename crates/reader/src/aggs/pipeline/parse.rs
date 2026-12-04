//! The body of a sibling pipeline aggregation
//! (`BucketMetricsPipelineAggregationBuilder`'s parser) and the checks
//! `AggregatorFactories.Builder.validate` makes of its `buckets_path`.

use crate::aggs::metric::percentiles::double_value;
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::pipeline::{
    BucketValue, DEFAULT_PERCENTS, PipelineAgg, PipelineKind, SiblingOptions,
};
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::failure::Failure;

/// Reads the body of a `kind` aggregation named `name`, the parser on its
/// start object.
pub fn parse_body(
    p: &mut Parser<'_>,
    name: &str,
    kind: PipelineKind,
) -> Result<PipelineAgg, DslError> {
    let mut path: Option<String> = None;
    let mut insert_zeros = false;
    let mut percents: Option<Vec<f64>> = None;
    let mut keyed: Option<bool> = None;
    let mut sigma: Option<f64> = None;
    let mut key = "";
    loop {
        let token = match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                key = p.text();
                continue;
            }
            Some(token) => token,
        };
        match (key, token) {
            // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
            ("buckets_path", Kind::String) => path = Some(p.text().to_owned()),
            ("buckets_path", Kind::StartArray) => {
                // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                let mut paths = Vec::new();
                loop {
                    match p.next_token() {
                        Some(Kind::EndArray) | None => break,
                        // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                        Some(Kind::String) => paths.push(p.text().to_owned()),
                        Some(other) => return Err(unexpected(p, other, key, name)),
                    }
                }
                if paths.len() != 1 {
                    // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                    return Err(DslError::unsupported(&format!(
                        "a [{}] aggregation with {} [buckets_path]s",
                        kind.name(),
                        paths.len()
                    )));
                }
                path = paths.pop();
            }
            ("gap_policy", Kind::String) => match p.text() {
                "skip" => insert_zeros = false,
                "insert_zeros" => insert_zeros = true,
                other => {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!(
                            "Invalid gap policy: [{other}], accepted values: [insert_zeros, skip]"
                        ),
                    ));
                }
            },
            ("format", Kind::String) => {
                // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                return Err(DslError::unsupported(&format!(
                    "the [format] of a [{}] aggregation",
                    kind.name()
                )));
            }
            ("percents", Kind::StartArray) if kind == PipelineKind::Percentiles => {
                // ALLOC: one entry a percent, bounded by the request body.
                let mut read = Vec::new();
                loop {
                    match p.next_token() {
                        Some(Kind::EndArray) | None => break,
                        // ALLOC: as above.
                        Some(token) => read.push(double_value(token, p.text())?),
                    }
                }
                percents = Some(read);
            }
            ("keyed", Kind::Bool) if kind == PipelineKind::Percentiles => {
                keyed = Some(p.text() == "true");
            }
            ("sigma", Kind::Number) if kind == PipelineKind::ExtendedStats => {
                sigma = Some(double_value(token, p.text())?);
            }
            (_, Kind::StartObject | Kind::StartArray) => {
                return Err(unexpected(p, token, key, name));
            }
            (_, other) => return Err(unexpected(p, other, key, name)),
        }
    }
    let Some(path) = path else {
        return Err(DslError::parsing(
            p.location(),
            // ALLOC: error path; one message.
            format!("Missing required field [buckets_path] for aggregation [{name}]"),
        ));
    };
    let options = options(percents, keyed, sigma)?;
    let (agg, value) = split_path(&path, name, kind)?;
    Ok(PipelineAgg {
        // ALLOC: one name a pipeline aggregation, bounded by the body's recording.
        name: name.to_owned(),
        kind,
        path,
        agg,
        value,
        insert_zeros,
        host: None,
        lag: 1,
        sort: None,
        script: None,
        options,
    })
}

/// The options a body set, checked as the builder's setters check them once
/// the body is read (`setPercents`, `sigma`).
fn options(
    percents: Option<Vec<f64>>,
    keyed: Option<bool>,
    sigma: Option<f64>,
) -> Result<Option<Box<SiblingOptions>>, DslError> {
    if let Some(sigma) = sigma {
        if sigma < 0.0 {
            return Err(DslError::illegal("sigma must be a non-negative double"));
        }
        // ALLOC: one a pipeline aggregation, bounded by the request.
        return Ok(Some(Box::new(SiblingOptions::Sigma(sigma))));
    }
    if percents
        .as_ref()
        .is_some_and(|p| p.iter().any(|p| *p < 0.0 || *p > 100.0))
    {
        return Err(DslError::illegal(
            "percents must only contain non-null doubles from 0.0-100.0 inclusive",
        ));
    }
    if percents.is_none() && keyed.is_none() {
        return Ok(None);
    }
    // ALLOC: one a pipeline aggregation, bounded by the request.
    Ok(Some(Box::new(SiblingOptions::Percentiles {
        // ALLOC: the default percents, seven entries.
        percents: percents.unwrap_or_else(|| DEFAULT_PERCENTS.to_vec()),
        keyed: keyed.unwrap_or(true),
    })))
}

fn unexpected(p: &Parser<'_>, token: Kind, key: &str, name: &str) -> DslError {
    DslError::parsing(
        p.location(),
        // ALLOC: error path; one message.
        format!("Unexpected token {} [{key}] in [{name}]", token.name()),
    )
}

/// `AggregationPath.parse` of the two shapes served: `agg>_count`,
/// `agg>sub` and `agg>sub.metric`. Any other path parses as
/// [`BucketValue::Other`], which validation then refuses.
pub(super) fn split_path(
    path: &str,
    name: &str,
    kind: PipelineKind,
) -> Result<(String, BucketValue), DslError> {
    let mut elements = path.split('>');
    let agg = elements.next().unwrap_or_default();
    // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
    let rest: Vec<&str> = elements.collect();
    let refuse = || {
        // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
        DslError::unsupported(&format!(
            "the [buckets_path] [{path}] of the [{}] aggregation [{name}]",
            kind.name()
        ))
    };
    if agg.is_empty() || agg.contains(['[', '.']) {
        return Err(refuse());
    }
    // ALLOC: one name a pipeline aggregation, bounded by the body's recording.
    let agg = agg.to_owned();
    let [sub] = rest.as_slice() else {
        // ALLOC: as above.
        let second = rest.first().map(|s| (*s).to_owned());
        return Ok((agg, BucketValue::Other { second }));
    };
    if sub.is_empty() || sub.contains('[') {
        return Err(refuse());
    }
    let value = if *sub == "_count" {
        BucketValue::Count
    } else {
        let (sub, metric) = sub.split_once('.').unwrap_or((sub, "value"));
        if sub.is_empty() || metric.is_empty() || sub.starts_with('_') {
            return Err(refuse());
        }
        BucketValue::Sub {
            // ALLOC: one name a pipeline aggregation, bounded by the body's recording.
            name: sub.to_owned(),
            // ALLOC: as above.
            metric: metric.to_owned(),
        }
    };
    Ok((agg, value))
}

pub(super) fn validation(reason: String) -> DslError {
    DslError::Failure(Failure::plain(
        "action_request_validation_exception",
        // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
        format!("Validation Failed: 1: {reason};"),
    ))
}

/// The sibling pipelines `mine` found inside the aggregation `path` names,
/// checked against the aggregations `aggs` beside them as at the top level,
/// and each given that aggregation as its host: its result is written in
/// every bucket of it.
///
/// # Errors
///
/// As [`validate`].
pub fn host_siblings(
    aggs: &[MetricAgg],
    mut mine: Vec<PipelineAgg>,
    path: &[String],
) -> Result<Vec<PipelineAgg>, DslError> {
    validate(aggs, &mine)?;
    let host = path.join(">");
    for pipe in &mut mine {
        pipe.host = Some(host.clone()); // ALLOC: one name a pipeline.
    }
    Ok(mine)
}

/// `AggregatorFactories.Builder.validate` of `pipelines` against the
/// top-level `aggs`: the aggregation each path names must exist and hold
/// buckets, and hold the sub-aggregation it names.
///
/// # Errors
///
/// The request's validation failure, or a refusal of a path this node cannot
/// resolve.
pub fn validate(aggs: &[MetricAgg], pipelines: &[PipelineAgg]) -> Result<(), DslError> {
    // A parent pipeline was checked inside the aggregation that holds it.
    // ALLOC: one entry a pipeline aggregation, bounded by the request's.
    let siblings: Vec<&PipelineAgg> = pipelines.iter().filter(|p| p.host.is_none()).collect();
    for pipeline in siblings.iter().copied() {
        if aggs.iter().any(|a| a.name == pipeline.name)
            || siblings.iter().filter(|q| q.name == pipeline.name).count() > 1
        {
            return Err(DslError::illegal(
                // ALLOC: error path; one message.
                format!(
                    "Two sibling aggregations cannot have the same name: [{}]",
                    pipeline.name
                ),
            ));
        }
        let Some(target) = aggs.iter().find(|a| a.name == pipeline.agg) else {
            return Err(validation(if pipeline.agg == pipeline.name {
                // ALLOC: error path; one message.
                format!(
                    "Cyclical dependency found with pipeline aggregator [{}]",
                    pipeline.name
                )
            } else {
                // ALLOC: error path; one message.
                format!("No aggregation found for path [{}]", pipeline.path)
            }));
        };
        if !has_buckets(target.metric) {
            let Some(class) = metric_builder(target.metric) else {
                // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                return Err(DslError::unsupported(&format!(
                    "a [{}] aggregation over a [{}] aggregation",
                    pipeline.kind.name(),
                    target.metric.name()
                )));
            };
            // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
            return Err(validation(format!(
                "The first aggregation in buckets_path must be a multi-bucket aggregation for \
                 aggregation [{}] found :org.opensearch.search.aggregations.metrics.{class} for \
                 buckets path: {}",
                pipeline.name, pipeline.path
            )));
        }
        if let BucketValue::Other { second } = &pipeline.value {
            if let Some(second) = second.as_ref().filter(|s| !s.is_empty() && *s != "_count")
                && !target
                    .subs
                    .iter()
                    .any(|s| s.name == second.split('.').next().unwrap_or(second))
            {
                // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                return Err(validation(format!(
                    "No aggregation [{second}] found for path [{}]",
                    pipeline.path
                )));
            }
            // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
            return Err(DslError::unsupported(&format!(
                "the [buckets_path] [{}] of the [{}] aggregation [{}]",
                pipeline.path,
                pipeline.kind.name(),
                pipeline.name
            )));
        }
        if let BucketValue::Sub { name, metric } = &pipeline.value {
            let Some(sub) = target.subs.iter().find(|s| &s.name == name) else {
                // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                return Err(validation(format!(
                    "No aggregation [{name}] found for path [{}]",
                    pipeline.path
                )));
            };
            if !reads_metric(sub.metric, metric) {
                // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
                return Err(DslError::unsupported(&format!(
                    "the [buckets_path] [{}] of the [{}] aggregation [{}]",
                    pipeline.path,
                    pipeline.kind.name(),
                    pipeline.name
                )));
            }
        }
    }
    Ok(())
}

/// Whether `metric` is a bucket aggregation whose rendered body this node
/// reads buckets from.
pub(super) fn has_buckets(metric: Metric) -> bool {
    matches!(
        metric,
        Metric::Terms
            | Metric::Histogram
            | Metric::DateHistogram
            | Metric::Range
            | Metric::DateRange
            | Metric::GeoDistance
    )
}

/// The `…AggregationBuilder` class of a metric a path may wrongly start at.
pub(super) fn metric_builder(metric: Metric) -> Option<&'static str> {
    Some(match metric {
        Metric::Min => "MinAggregationBuilder",
        Metric::Max => "MaxAggregationBuilder",
        Metric::Sum => "SumAggregationBuilder",
        Metric::Avg => "AvgAggregationBuilder",
        Metric::Stats => "StatsAggregationBuilder",
        Metric::ValueCount => "ValueCountAggregationBuilder",
        Metric::Cardinality => "CardinalityAggregationBuilder",
        _ => return None,
    })
}

/// Whether the sub-aggregation of type `sub` has the member `metric` in its
/// body as a number: `value` of the single-value metrics, and a stats'
/// `count`, `min`, `max`, `avg` and `sum`.
pub(super) fn reads_metric(sub: Metric, metric: &str) -> bool {
    match sub {
        Metric::Min
        | Metric::Max
        | Metric::Sum
        | Metric::Avg
        | Metric::ValueCount
        | Metric::Cardinality => metric == "value",
        Metric::Stats => matches!(metric, "count" | "min" | "max" | "avg" | "sum"),
        _ => false,
    }
}
