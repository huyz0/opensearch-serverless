//! Parent pipeline aggregations over the rendered body of the bucket
//! aggregation they sit in: `derivative`, `cumulative_sum` and `serial_diff` add a result to
//! each bucket (listed after the bucket's sub-aggregations, in the order the
//! pipelines run), `bucket_sort` sorts and trims the buckets, each as
//! OpenSearch 3.10.0's `PipelineAggregator.reduce` does after the final reduce.

use std::cmp::Ordering;
use std::io;

use oss_doc::mapping::json::{Json, java_cmp, parse};

use crate::aggs::metric::double::write_java_double;
use crate::aggs::pipeline::compute::{self, member, resolve};
use crate::aggs::pipeline::script;
use crate::aggs::pipeline::{BucketValue, PipelineAgg, PipelineKind, SiblingOptions};

/// One bucket with its key when the buckets are keyed.
pub(super) type Entry = (Option<String>, Json);

/// `body`, the rendered body of a bucket aggregation (braces included), with
/// `pipelines` (the parent pipelines inside it) applied in the order their
/// paths allow, as the bytes to write in its place. `typed` is whether keys
/// are written as `type#name`.
///
/// # Errors
///
/// An [`io::Error`] when the body is too large to read back, or the
/// pipelines read one another in a cycle.
pub fn apply(body: &[u8], pipelines: &[&PipelineAgg], typed: bool) -> io::Result<Vec<u8>> {
    // ALLOC: the rendered buckets of one aggregation, read back whole; the parse refuses more than 8 MiB.
    let mut tree = parse(body).map_err(|_| {
        io::Error::other("the buckets of a pipeline aggregation's host are too large to read")
    })?;
    if !apply_tree(&mut tree, pipelines, typed)? {
        return Ok(body.to_vec()); // ALLOC: the body, unchanged.
    }
    Ok(tree.to_json().into_bytes())
}

/// [`apply`] over a body already read: `pipelines` run over the buckets of
/// `tree`; whether it held buckets to run them over.
fn apply_tree(tree: &mut Json, pipelines: &[&PipelineAgg], typed: bool) -> io::Result<bool> {
    let Json::Obj(members) = tree else {
        return Ok(false);
    };
    let Some(at) = members.iter().position(|(k, _)| k == "buckets") else {
        return Ok(false);
    };
    let keyed = matches!(members[at].1, Json::Obj(_));
    let mut entries: Vec<Entry> = match std::mem::replace(&mut members[at].1, Json::Null) {
        // ALLOC: one entry a bucket of the host, at most the 65,535-bucket limit.
        Json::Arr(items) => items.into_iter().map(|b| (None, b)).collect(),
        // ALLOC: as above.
        Json::Obj(items) => items.into_iter().map(|(k, b)| (Some(k), b)).collect(),
        other => {
            members[at].1 = other;
            return Ok(false);
        }
    };
    let order = execution_order(pipelines)?;
    for &pipe in &order {
        match pipe.kind {
            PipelineKind::Derivative => derive(&mut entries, pipe, typed),
            PipelineKind::CumulativeSum => accumulate(&mut entries, pipe, typed),
            PipelineKind::SerialDiff => serial_diff(&mut entries, pipe, typed),
            PipelineKind::BucketScript => script::script(&mut entries, pipe, typed)?,
            PipelineKind::BucketSelector => script::select(&mut entries, pipe)?,
            PipelineKind::MovingFn => super::moving::moving(&mut entries, pipe, typed)?,
            _ => sort(&mut entries, pipe),
        }
    }
    members[at].1 = if keyed {
        // ALLOC: one entry a bucket, as above.
        Json::Obj(
            entries
                .into_iter()
                .map(|(k, b)| (k.unwrap_or_default(), b))
                // ALLOC: one entry or message bounded by the request's pipelines and names.
                .collect(),
        )
    } else {
        // ALLOC: as above.
        Json::Arr(entries.into_iter().map(|(_, b)| b).collect())
    };
    Ok(true)
}

/// `body`, the rendered body of a top-level bucket aggregation, with the
/// parent pipelines inside the aggregations beneath it applied. Each sits in
/// the aggregation its `host` path names (`top>inner>...`); it runs over that
/// aggregation's buckets in every bucket of the ones above, the innermost
/// first, as each aggregation reduces before the one holding it.
///
/// # Errors
///
/// As [`apply`].
pub fn apply_nested(body: &[u8], pipelines: &[&PipelineAgg], typed: bool) -> io::Result<Vec<u8>> {
    // ALLOC: the rendered buckets of one aggregation, read back whole; the parse refuses more than 8 MiB.
    let mut tree = parse(body).map_err(|_| {
        io::Error::other("the buckets of a pipeline aggregation's host are too large to read")
    })?;
    // ALLOC: one path a pipeline, bounded by the request's.
    let mut hosts: Vec<&str> = pipelines.iter().filter_map(|p| p.host.as_deref()).collect();
    hosts.sort_by_key(|h| std::cmp::Reverse(h.matches('>').count()));
    hosts.dedup();
    for host in hosts {
        let held: Vec<&PipelineAgg> = pipelines
            .iter()
            .copied()
            .filter(|p| p.host.as_deref() == Some(host))
            // ALLOC: one entry a pipeline, bounded by the request's.
            .collect();
        // ALLOC: one name a level of nesting, bounded by the nesting limit.
        let path: Vec<&str> = host.split('>').skip(1).collect();
        // A sibling pipeline works inside each bucket of its host, which a
        // reduce does before the host's own parent pipelines run.
        let (parents, siblings): (Vec<&PipelineAgg>, Vec<&PipelineAgg>) =
            held.into_iter().partition(|p| p.kind.is_parent());
        if !siblings.is_empty() {
            run_at(&mut tree, &path, &mut |host| {
                siblings_in(host, &siblings, typed)
            })?;
        }
        if !parents.is_empty() {
            run_at(&mut tree, &path, &mut |host| {
                apply_tree(host, &parents, typed).map(|_| ())
            })?;
        }
    }
    Ok(tree.to_json().into_bytes())
}

/// Runs `leaf` over the aggregation `path` names beneath `node`, in every
/// bucket of `node` (or over `node` itself when `path` is empty).
fn run_at(
    node: &mut Json,
    path: &[&str],
    leaf: &mut dyn FnMut(&mut Json) -> io::Result<()>,
) -> io::Result<()> {
    let Some((first, rest)) = path.split_first() else {
        return leaf(node);
    };
    let mut visit = |container: &mut Json| -> io::Result<()> {
        let Json::Obj(members) = container else {
            return Ok(());
        };
        let found = members
            .iter_mut()
            .find(|(k, _)| k == first || k.split_once('#').is_some_and(|(_, n)| n == *first));
        match found {
            Some((_, inner)) => run_at(inner, rest, leaf),
            None => Ok(()),
        }
    };
    let Json::Obj(members) = node else {
        return Ok(());
    };
    match members.iter_mut().find(|(k, _)| k == "buckets") {
        Some((_, Json::Arr(items))) => items.iter_mut().try_for_each(visit),
        Some((_, Json::Obj(items))) => items.iter_mut().try_for_each(|(_, b)| visit(b)),
        _ => visit(node),
    }
}

/// Adds each sibling pipeline's result to every bucket of `host`: the value
/// computed over the sub-aggregation of that bucket its path names.
fn siblings_in(host: &mut Json, siblings: &[&PipelineAgg], typed: bool) -> io::Result<()> {
    let Json::Obj(members) = host else {
        return Ok(());
    };
    // ALLOC: one reference a bucket of the host, at most the 65,535-bucket limit.
    let buckets: Vec<&mut Json> = match members.iter_mut().find(|(k, _)| k == "buckets") {
        // ALLOC: as above.
        Some((_, Json::Arr(items))) => items.iter_mut().collect(),
        // ALLOC: as above.
        Some((_, Json::Obj(items))) => items.iter_mut().map(|(_, b)| b).collect(),
        _ => return Ok(()),
    };
    for bucket in buckets {
        for pipe in siblings {
            let target = member(bucket, &pipe.agg).map(Json::to_json);
            let Some(target) = target else { continue };
            // ALLOC: one result a bucket, bounded by the bucket limit.
            let mut body = vec![b'{'];
            compute::write_result(&mut body, pipe, target.as_bytes())?;
            body.push(b'}');
            let result = parse(&body)
                .map_err(|_| io::Error::other("a pipeline aggregation's result is not JSON"))?;
            if let Json::Obj(fields) = bucket {
                let key = if typed {
                    // ALLOC: one key a bucket.
                    format!("{}#{}", pipe.kind.result_type(), pipe.name)
                } else {
                    pipe.name.clone() // ALLOC: as above.
                };
                fields.push((key, result));
            }
        }
    }
    Ok(())
}

/// The pipelines in the order they run: request order, except that one that
/// reads another's result waits for it.
fn execution_order<'a>(pipelines: &[&'a PipelineAgg]) -> io::Result<Vec<&'a PipelineAgg>> {
    // ALLOC: one entry a pipeline, bounded by the request's.
    let mut left: Vec<&PipelineAgg> = pipelines.to_vec();
    // ALLOC: as above.
    let mut done: Vec<&PipelineAgg> = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let ready = left.iter().position(|p| {
            reads(p).iter().all(|name| {
                !left
                    .iter()
                    .any(|q| !std::ptr::eq(*q, *p) && q.name == **name)
            })
        });
        let Some(at) = ready else {
            return Err(io::Error::other(
                "parent pipeline aggregations read one another's results in a cycle",
            ));
        };
        done.push(left.remove(at));
    }
    Ok(done)
}

/// The sub-aggregation names a pipeline reads.
fn reads(pipe: &PipelineAgg) -> Vec<&String> {
    pipe.sort
        .iter()
        .flat_map(|s| s.fields.iter().map(|(value, _)| value))
        .chain(
            pipe.script
                .iter()
                .flat_map(|s| s.vars.iter().map(|(_, v)| v)),
        )
        .chain(std::iter::once(&pipe.value))
        .filter_map(|value| match value {
            BucketValue::Sub { name, .. } => Some(name),
            _ => None,
        })
        // ALLOC: one name a path, bounded by the request's.
        .collect()
}

/// `{"value":v}`, `null` for a value that is not a finite number.
fn simple_value(value: f64) -> Json {
    let number = if value.is_finite() {
        // ALLOC: one number's text.
        let mut text = Vec::new();
        let _ = write_java_double(&mut text, value);
        Json::Num(String::from_utf8(text).unwrap_or_default())
    } else {
        Json::Null
    };
    // ALLOC: one result a bucket.
    Json::Obj(vec![("value".to_owned(), number)])
}

/// Adds the result `value` of `pipe` to `bucket`.
pub(super) fn put(bucket: &mut Json, pipe: &PipelineAgg, typed: bool, value: f64) {
    if let Json::Obj(members) = bucket {
        let key = if typed {
            // ALLOC: one key a bucket.
            format!("{}#{}", pipe.kind.result_type(), pipe.name)
        } else {
            pipe.name.clone() // ALLOC: as above.
        };
        members.push((key, simple_value(value)));
    }
}

/// `DerivativePipelineAggregator.reduce`: from the second bucket on, the
/// difference from the bucket before it, the last value kept even when it
/// is a gap.
///
/// With a `unit`, each result also carries `normalized_value`: the
/// difference per unit of the distance between the two buckets' keys,
/// written when that distance is above zero.
fn derive(entries: &mut [Entry], pipe: &PipelineAgg, typed: bool) {
    let unit = match pipe.options.as_deref() {
        Some(SiblingOptions::Unit(ms)) => Some(*ms),
        _ => None,
    };
    let mut last: Option<(f64, f64)> = None;
    for (_, bucket) in entries.iter_mut() {
        let value = resolve(bucket, &pipe.value, pipe.insert_zeros);
        let key = key_as_long(bucket);
        if let Some((last_value, last_key)) = last {
            let gradient = value - last_value;
            put(bucket, pipe, typed, gradient);
            if let Some(unit) = unit {
                normalize(bucket, gradient, (key - last_key) / unit);
            }
        }
        last = Some((value, key));
    }
}

/// `resolveBucketKeyAsLong`: a bucket's numeric key, truncated as Java's
/// `longValue` truncates it.
fn key_as_long(bucket: &Json) -> f64 {
    let Json::Obj(members) = bucket else {
        return f64::NAN;
    };
    members
        .iter()
        .find(|(k, _)| k == "key")
        .and_then(|(_, v)| match v {
            Json::Num(text) => text.parse::<f64>().ok(),
            _ => None,
        })
        .map_or(f64::NAN, f64::trunc)
}

/// `InternalDerivative`'s `normalized_value`, after the result `put` wrote:
/// `null` when it is not finite, nothing when `factor` is not above zero.
fn normalize(bucket: &mut Json, gradient: f64, factor: f64) {
    if factor.is_nan() || factor <= 0.0 {
        return;
    }
    let Json::Obj(members) = bucket else {
        return;
    };
    let Some((_, Json::Obj(result))) = members.last_mut() else {
        return;
    };
    let normalized = match simple_value(gradient / factor) {
        Json::Obj(mut value) => value.pop().map_or(Json::Null, |(_, v)| v),
        _ => Json::Null,
    };
    // ALLOC: one member a bucket's result.
    result.push(("normalized_value".to_owned(), normalized));
}

/// `CumulativeSumPipelineAggregator.reduce`: the running sum, a bucket
/// with no value adding nothing.
fn accumulate(entries: &mut [Entry], pipe: &PipelineAgg, typed: bool) {
    let mut sum = 0.0;
    for (_, bucket) in entries.iter_mut() {
        let value = resolve(bucket, &pipe.value, true);
        if !value.is_nan() {
            sum += value;
        }
        put(bucket, pipe, typed, sum);
    }
}

/// `SerialDiffPipelineAggregator.reduce`: the difference from the bucket
/// `lag` buckets before, for a bucket and that one both having a value; a
/// gap adds no result there, and counts as a position all the same.
fn serial_diff(entries: &mut [Entry], pipe: &PipelineAgg, typed: bool) {
    let values: Vec<f64> = entries
        .iter()
        .map(|(_, bucket)| resolve(bucket, &pipe.value, pipe.insert_zeros))
        // ALLOC: one number a bucket of the host, at most the 65,535-bucket limit.
        .collect();
    for (at, (_, bucket)) in entries.iter_mut().enumerate() {
        let Some(back) = at.checked_sub(pipe.lag) else {
            continue;
        };
        let (this, lagged) = (values[at], values[back]);
        if !this.is_nan() && !lagged.is_nan() {
            put(bucket, pipe, typed, this - lagged);
        }
    }
}

/// What a bucket sorts by: a number, or a key's text.
enum Sorted {
    Num(f64),
    Text(String),
}

fn compare(a: &Sorted, b: &Sorted) -> Ordering {
    match (a, b) {
        (Sorted::Num(x), Sorted::Num(y)) => x.total_cmp(y),
        (Sorted::Text(x), Sorted::Text(y)) => java_cmp(x, y),
        _ => Ordering::Equal,
    }
}

/// `BucketSortPipelineAggregator.reduce`: buckets with none of the sort
/// values dropped, the rest ordered by the sorts (a bucket lacking a value
/// after the ones that have it), then the window of `from` and `size`.
fn sort(entries: &mut Vec<Entry>, pipe: &PipelineAgg) {
    let Some(spec) = &pipe.sort else {
        return;
    };
    if !spec.fields.is_empty() {
        // ALLOC: one list of sort values a bucket.
        let mut keyed: Vec<(Vec<Option<Sorted>>, Entry)> = std::mem::take(entries)
            .into_iter()
            .map(|entry| {
                let values = spec
                    .fields
                    .iter()
                    .map(|(value, _)| match value {
                        BucketValue::Key => match entry.1.get("key") {
                            Some(Json::Num(n)) => n.parse().ok().map(Sorted::Num),
                            Some(Json::Str(s)) => Some(Sorted::Text(s.clone())),
                            _ => None,
                        },
                        other => {
                            let v = resolve(&entry.1, other, pipe.insert_zeros);
                            (!v.is_nan()).then_some(Sorted::Num(v))
                        }
                    })
                    // ALLOC: one entry or message bounded by the request's pipelines and names.
                    .collect();
                (values, entry)
            })
            // ALLOC: one entry or message bounded by the request's pipelines and names.
            .collect();
        keyed.retain(|(values, _)| values.iter().any(Option::is_some));
        keyed.sort_by(|(a, _), (b, _)| {
            for ((x, y), (_, desc)) in a.iter().zip(b).zip(&spec.fields) {
                let order = match (x, y) {
                    (None, None) => continue,
                    (None, Some(_)) => return Ordering::Greater,
                    (Some(_), None) => return Ordering::Less,
                    (Some(x), Some(y)) if *desc => compare(x, y).reverse(),
                    (Some(x), Some(y)) => compare(x, y),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
            Ordering::Equal
        });
        entries.extend(keyed.into_iter().map(|(_, entry)| entry));
    }
    let from = spec.from.min(entries.len());
    entries.drain(..from);
    if let Some(size) = spec.size {
        entries.truncate(size);
    }
}
