//! The `filters` aggregation's request and shard-level result
//! (`FiltersAggregationBuilder`, `InternalFilters` at OpenSearch 3.10.0),
//! and the reduce of results across shards (`InternalFilters.reduce`).

use std::cmp::Ordering;

use crate::aggs::bucket::running;
use crate::aggs::bucket::sub_values::reduce_fixed;
use crate::aggs::metric::Metric;
use crate::aggs::partial::{Format, Value};
use crate::dsl::Query;

/// The key of the bucket for documents matching no filter, unless asked.
pub const DEFAULT_OTHER_KEY: &str = "_other_";

/// What a `filters` aggregation asks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FiltersSpec {
    /// A `filter`: one filter, written as its document count alone.
    pub single: bool,
    /// The filters were given as an object: the buckets are written as an
    /// object named by their keys.
    pub keyed: bool,
    /// The key of the bucket of documents matching no filter; `None` for no
    /// such bucket.
    pub other_key: Option<String>,
    /// `(key, filter)`: sorted by key when keyed (as the builder sorts
    /// them), in request order, keyed `0`, `1`, ..., otherwise.
    pub filters: Vec<(String, Query)>,
    /// An `ip_range`'s ranges: each filter's `from` and `to` as text, `None`
    /// for an open end; empty for every other aggregation.
    pub bounds: Vec<(Option<String>, Option<String>)>,
    /// A `sampler`'s `shard_size`: its one filter is the shard's top that
    /// many documents by score; `None` for every other aggregation.
    pub sample: Option<usize>,
}

/// `String.compareTo`: by UTF-16 code unit.
pub fn compare_keys(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Which aggregation a [`FiltersResult`] stands for: the four that count documents in one or
/// several filtered buckets share its shape, and `typed_keys` names them apart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FilterKind {
    /// `filters`.
    #[default]
    Filters,
    /// `adjacency_matrix`: the buckets with documents, none other.
    AdjacencyMatrix,
    /// `filter`.
    Filter,
    /// `missing`.
    Missing,
    /// `nested`.
    Nested,
    /// `reverse_nested`.
    ReverseNested,
    /// `ip_range`: each bucket also writes its range's bounds.
    IpRange,
    /// `sampler`.
    Sampler,
}

impl FilterKind {
    /// The kind of the aggregation `metric` names.
    pub fn of(metric: Metric) -> Self {
        match metric {
            Metric::AdjacencyMatrix => Self::AdjacencyMatrix,
            Metric::Filter => Self::Filter,
            Metric::Missing => Self::Missing,
            Metric::Nested => Self::Nested,
            Metric::ReverseNested => Self::ReverseNested,
            Metric::IpRange => Self::IpRange,
            Metric::Sampler => Self::Sampler,
            _ => Self::Filters,
        }
    }

    /// The type name `InternalAggregation.getWriteableName` gives the result.
    pub fn type_name(self) -> &'static str {
        match self {
            Self::Filters => "filters",
            Self::AdjacencyMatrix => "adjacency_matrix",
            Self::Filter => "filter",
            Self::Missing => "missing",
            Self::Nested => "nested",
            Self::ReverseNested => "reverse_nested",
            Self::IpRange => "ip_range",
            Self::Sampler => "sampler",
        }
    }
}

/// What one shard (or one reduce) holds for a `filters`: `InternalFilters`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FiltersResult {
    /// The aggregation this result is of.
    pub kind: FilterKind,
    /// A `filter`'s result: one bucket, written as its document count alone.
    pub single: bool,
    /// Written as an object named by the keys.
    pub keyed: bool,
    /// `(key, doc count)`: one a filter, then the other bucket if asked.
    pub buckets: Vec<(String, u64)>,
    /// An `ip_range`'s bounds, one a bucket ([`FiltersSpec::bounds`]).
    pub bounds: Vec<(Option<String>, Option<String>)>,
    /// The name and format of each sub-aggregation, in request order.
    pub sub_meta: Vec<(String, Format)>,
    /// Each bucket's sub-aggregation values, one list a bucket in the order
    /// of `buckets`; empty when there are no sub-aggregations.
    pub subs: Vec<Vec<Value>>,
}

/// `InternalFilters.reduce`: each bucket's counts add. `None` unless there
/// is a part, every part is a `filters` and all have the same buckets.
pub fn reduce(parts: &[Value]) -> Option<Value> {
    // ALLOC: one reference a shard, bounded by the shards that answered.
    let results: Option<Vec<&FiltersResult>> = parts
        .iter()
        .map(|p| match p {
            Value::Filters(r) => Some(r.as_ref()),
            _ => None,
        })
        // ALLOC: one reference a shard, as above.
        .collect();
    let results = results?;
    let (first, rest) = results.split_first()?;
    let same = |r: &&FiltersResult| {
        r.keyed == first.keyed
            && r.kind == first.kind
            && r.single == first.single
            && r.sub_meta.len() == first.sub_meta.len()
            && r.buckets.len() == first.buckets.len()
            && r.buckets
                .iter()
                .zip(&first.buckets)
                .all(|(a, b)| a.0 == b.0)
    };
    if !rest.iter().all(same) {
        return None;
    }
    let mut merged = (*first).clone();
    for other in rest {
        for (into, from) in merged.buckets.iter_mut().zip(&other.buckets) {
            into.1 = into.1.saturating_add(from.1);
        }
    }
    merged.subs = reduce_fixed(
        // ALLOC: one reference a shard, as above.
        &results
            .iter()
            .map(|r| r.subs.as_slice())
            .collect::<Vec<_>>(),
        merged.buckets.len(),
    );
    if !running::add(merged.buckets.len()) {
        return None;
    }
    // ALLOC: one box a `filters`, bounded by the request's.
    Some(Value::Filters(Box::new(merged)))
}
