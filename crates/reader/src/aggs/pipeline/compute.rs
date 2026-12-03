//! A sibling pipeline aggregation's result over the rendered body of the
//! aggregation it reads (`BucketMetricsPipelineAggregator.doReduce` and its
//! `avg`, `sum`, `min`, `max`, `stats`, `extended_stats` and `percentiles`
//! collectors).

use std::io::{self, Write};

use oss_doc::mapping::json::{Json, parse};
use oss_rest::write_json_str;

use crate::aggs::metric::double::write_java_double;
use crate::aggs::metric::render::write_extended;
use crate::aggs::pipeline::{
    BucketValue, DEFAULT_PERCENTS, DEFAULT_SIGMA, PipelineAgg, PipelineKind, SiblingOptions,
};

/// Writes the body of `pipeline`'s result (the members after the braces) from
/// `target`, the rendered body of the aggregation it reads, braces included.
///
/// # Errors
///
/// An [`io::Error`] when the body is too large to read back, or the writer
/// fails.
pub fn write_result(out: &mut dyn Write, pipeline: &PipelineAgg, target: &[u8]) -> io::Result<()> {
    // ALLOC: the rendered buckets of one aggregation, read back whole; the parse refuses more than 8 MiB.
    let tree = parse(target).map_err(|_| {
        io::Error::other("the buckets of a pipeline aggregation's input are too large to read")
    })?;
    let buckets = buckets_of(&tree);
    // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
    let mut keys: Vec<String> = Vec::new();
    // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
    let mut values: Vec<f64> = Vec::new();
    for (key, bucket) in &buckets {
        let value = match resolve(bucket, &pipeline.value, pipeline.insert_zeros) {
            v if !v.is_nan() => v,
            _ => continue,
        };
        // ALLOC: one entry a bucket of the input, at most the 65,535-bucket limit.
        keys.push(key.clone());
        // ALLOC: as above.
        values.push(value);
    }
    match pipeline.kind {
        PipelineKind::Avg => {
            let sum = values.iter().fold(0.0, |a, b| a + b);
            let count = values.len();
            if count == 0 {
                number(out, "value", f64::NAN)
            } else {
                #[allow(clippy::cast_precision_loss)]
                number(out, "value", sum / count as f64)
            }
        }
        PipelineKind::Sum => number(out, "value", values.iter().fold(0.0, |a, b| a + b)),
        PipelineKind::Min | PipelineKind::Max => {
            let min = pipeline.kind == PipelineKind::Min;
            let mut best = if min {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            };
            // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
            let mut at: Vec<&String> = Vec::new();
            for (key, value) in keys.iter().zip(&values) {
                let better = if min { *value < best } else { *value > best };
                if better {
                    best = *value;
                    at.clear();
                    at.push(key);
                } else if (*value - best).abs() == 0.0 {
                    at.push(key);
                }
            }
            number(out, "value", best)?;
            out.write_all(b",\"keys\":[")?;
            for (i, key) in at.iter().enumerate() {
                if i > 0 {
                    out.write_all(b",")?;
                }
                write_json_str(out, key)?;
            }
            out.write_all(b"]")
        }
        PipelineKind::Derivative
        | PipelineKind::CumulativeSum
        | PipelineKind::BucketSort
        | PipelineKind::SerialDiff
        | PipelineKind::BucketScript
        | PipelineKind::BucketSelector
        | PipelineKind::MovingFn => Err(io::Error::other(
            "a parent pipeline aggregation is not computed beside its bucket aggregation",
        )),
        PipelineKind::Stats => {
            let count = values.len();
            let sum = values.iter().fold(0.0, |a, b| a + b);
            let min = values.iter().copied().fold(f64::INFINITY, f64::min);
            let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            write!(out, "\"count\":{count},")?;
            let shown = |v: f64| if count == 0 { f64::NAN } else { v };
            number(out, "min", shown(min))?;
            out.write_all(b",")?;
            number(out, "max", shown(max))?;
            out.write_all(b",")?;
            #[allow(clippy::cast_precision_loss)]
            number(out, "avg", shown(sum / count as f64))?;
            out.write_all(b",")?;
            number(out, "sum", sum)
        }
        PipelineKind::ExtendedStats => {
            let sigma = match pipeline.options.as_deref() {
                Some(SiblingOptions::Sigma(sigma)) => *sigma,
                _ => DEFAULT_SIGMA,
            };
            let sum = values.iter().fold(0.0, |a, b| a + b);
            let squares = values.iter().fold(0.0, |a, b| a + b * b);
            let min = values.iter().copied().fold(f64::INFINITY, f64::min);
            let max = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let count = u64::try_from(values.len()).unwrap_or(u64::MAX);
            write_extended(out, false, count, sum, min, max, squares, sigma)
        }
        PipelineKind::Percentiles => {
            let (percents, keyed) = match pipeline.options.as_deref() {
                Some(SiblingOptions::Percentiles { percents, keyed }) => {
                    (percents.as_slice(), *keyed)
                }
                _ => (DEFAULT_PERCENTS.as_slice(), true),
            };
            values.sort_by(f64::total_cmp);
            write_percentiles(out, &values, percents, keyed)
        }
    }
}

/// `InternalPercentilesBucket.doXContentBody` over `sorted`: for each percent
/// the value at `Math.round(p / 100 * (n - 1))`, `null` with no values.
fn write_percentiles(
    out: &mut dyn Write,
    sorted: &[f64],
    percents: &[f64],
    keyed: bool,
) -> io::Result<()> {
    out.write_all(if keyed {
        b"\"values\":{"
    } else {
        b"\"values\":["
    })?;
    for (i, percent) in percents.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        let value = percentile(sorted, *percent);
        if keyed {
            out.write_all(b"\"")?;
            write_java_double(out, *percent)?;
            out.write_all(b"\":")?;
        } else {
            out.write_all(b"{\"key\":")?;
            write_java_double(out, *percent)?;
            out.write_all(b",\"value\":")?;
        }
        match value {
            Some(v) if v.is_finite() => write_java_double(out, v)?,
            _ => out.write_all(b"null")?,
        }
        if !keyed {
            out.write_all(b"}")?;
        }
    }
    out.write_all(if keyed { b"}" } else { b"]" })
}

/// The value at `Math.round(percent / 100 * (n - 1))` of `sorted`, `None`
/// when it is empty.
fn percentile(sorted: &[f64], percent: f64) -> Option<f64> {
    let last = sorted.len().checked_sub(1)?;
    // ARITH: none; a bucket count is far below 2^53, so the conversion is exact.
    #[allow(clippy::cast_precision_loss)]
    let at = (percent / 100.0) * last as f64;
    // `Math.round`, which for a value not below 0 is `f64::round`; a NaN
    // rounds to 0, as Java's does, and a percent is at most 100, so the index
    // is at most `last`.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let index = at.round().max(0.0) as usize;
    sorted.get(index.min(last)).copied()
}

/// `"key":` then `value`, or `null` when it is not a finite number.
fn number(out: &mut dyn Write, key: &str, value: f64) -> io::Result<()> {
    write!(out, "\"{key}\":")?;
    if value.is_finite() {
        write_java_double(out, value)
    } else {
        out.write_all(b"null")
    }
}

/// Each bucket of a rendered multi-bucket body as its key text
/// (`getKeyAsString`) and its object, for a list of buckets or keyed ones.
fn buckets_of(tree: &Json) -> Vec<(String, &Json)> {
    match tree.get("buckets") {
        Some(Json::Arr(items)) => items
            .iter()
            .map(|bucket| (key_text(bucket), bucket))
            // ALLOC: one entry a bucket of the input, at most the 65,535-bucket limit.
            .collect(),
        Some(Json::Obj(members)) => members
            .iter()
            .map(|(key, bucket)| (key.clone(), bucket))
            // ALLOC: as above.
            .collect(),
        _ => Vec::new(),
    }
}

fn key_text(bucket: &Json) -> String {
    match bucket.get("key_as_string").or_else(|| bucket.get("key")) {
        Some(Json::Str(text) | Json::Num(text)) => text.clone(),
        // ALLOC: error path or one name a pipeline aggregation, bounded by the request.
        _ => String::new(),
    }
}

/// What `bucket` contributes (`BucketHelpers.resolveBucketValue`): its value,
/// or for a gap (no value, an infinite one, or a bucket with no document read
/// by anything but `_count`) 0 under `insert_zeros` and NaN, to be skipped,
/// otherwise.
pub fn resolve(bucket: &Json, value: &BucketValue, insert_zeros: bool) -> f64 {
    let raw = read(bucket, value);
    let empty = !matches!(value, BucketValue::Count)
        && matches!(bucket.get("doc_count"), Some(Json::Num(n)) if n == "0");
    if raw.is_finite() && !empty {
        raw
    } else if insert_zeros {
        0.0
    } else {
        f64::NAN
    }
}

/// The member `name` of a bucket: written as `name`, or as `type#name` when
/// the keys are typed.
pub fn member<'a>(bucket: &'a Json, name: &str) -> Option<&'a Json> {
    let Json::Obj(members) = bucket else {
        return None;
    };
    members
        .iter()
        .find(|(k, _)| k == name || k.split_once('#').is_some_and(|(_, n)| n == name))
        .map(|(_, v)| v)
}

/// What `bucket` holds for `value`, NaN for none.
fn read(bucket: &Json, value: &BucketValue) -> f64 {
    let found = match value {
        BucketValue::Count => bucket.get("doc_count"),
        BucketValue::Sub { name, metric } => member(bucket, name).and_then(|sub| sub.get(metric)),
        BucketValue::Key => bucket.get("key"),
        BucketValue::Other { .. } => None,
    };
    match found {
        Some(Json::Num(text)) => text.parse().unwrap_or(f64::NAN),
        _ => f64::NAN,
    }
}
