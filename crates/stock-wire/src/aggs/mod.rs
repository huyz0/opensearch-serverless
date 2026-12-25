//! `InternalAggregations` on the wire, for the aggregations the Rust reader
//! serves.
//!
//! Ported from `server/src/main/java/org/opensearch/search/aggregations/`
//! at 3.10.0. `InternalAggregations.writeTo` writes a list of named
//! writeables: each result's writeable name, then `InternalAggregation`'s
//! name and metadata, then the result's own `doWriteTo`. A writeable name
//! not in [`PORTED`] (`scripted_metric`, a plugin's) is
//! refused by name: a result has no length prefix, so it cannot be skipped.

mod buckets;
mod composite;
mod histogram;
mod metrics;
mod order;
mod range;
mod result;
mod sketch;
mod terms;
mod top_hits;
mod wire;

#[cfg(test)]
mod tests;

use oss_transport::stream::{Input, Output};

use crate::search::wire::preallocated;
use crate::{Error, GenericValue};

pub use buckets::{Filters, FiltersBucket, SingleBucket};
pub use composite::{Composite, CompositeBucket, MissingOrder};
pub use histogram::{
    DateEmptyBuckets, DateHistogram, DateHistogramBucket, Histogram, HistogramBucket,
    HistogramEmptyBuckets, LongBounds, Rounding,
};
pub use metrics::{Avg, ExtendedStats, GeoBounds, GeoCentroid, SingleValue, Stats, WeightedAvg};
pub use order::BucketOrder;
pub use range::{Range, RangeBucket};
pub use result::{AggResult, PORTED};
pub use sketch::{Cardinality, HyperLogLog, MedianAbsoluteDeviation, Percentiles};
pub use terms::{MappedTerms, Terms, TermsBucket, TermsHeader};
pub use top_hits::TopHits;

/// How many levels of results may nest: the top-level list and up to 31
/// levels of buckets' sub-aggregations under it, on read and on write.
/// Stock sets no limit on the wire; a request that deep is far past what
/// any dashboard builds, and a recursive reader much deeper risks a worker
/// thread's stack.
pub const MAX_DEPTH: usize = 32;

/// `InternalAggregations`: the aggregation results of one shard or of a
/// reduce, in the order written.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct InternalAggregations {
    /// The results.
    pub aggregations: Vec<InternalAggregation>,
}

/// One `InternalAggregation`: its name, its metadata and its result.
#[derive(Debug, Clone, PartialEq)]
pub struct InternalAggregation {
    /// The aggregation's name in the request.
    pub name: String,
    /// The request's `meta`, a generic map ([`GenericValue::Map`]), or
    /// `None` when absent.
    pub metadata: Option<GenericValue>,
    /// The result, which names the writeable.
    pub result: AggResult,
}

impl InternalAggregations {
    /// Results in the given order.
    pub const fn new(aggregations: Vec<InternalAggregation>) -> Self {
        Self { aggregations }
    }

    /// `InternalAggregations.readFrom`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] naming the first writeable not ported; a wire
    /// error for bytes that break the encoding or nest past [`MAX_DEPTH`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        read_at(input, 0)
    }

    /// `InternalAggregations.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit, or a value Java could not have written
    /// (metadata that is not a map, a histogram whose empty-bucket info
    /// does not match its `min_doc_count`).
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_at(self, out, 0)
    }
}

impl InternalAggregation {
    /// A result with no metadata.
    pub fn new(name: impl Into<String>, result: AggResult) -> Self {
        Self {
            name: name.into(),
            metadata: None,
            result,
        }
    }

    fn read_at(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let what = "an aggregation result";
        let writeable = input.string(what)?;
        if !PORTED.contains(&writeable.as_str()) {
            return Err(Error::unsupported(what, writeable));
        }
        let name = input.string(what)?;
        let metadata = match GenericValue::read(input)? {
            GenericValue::Null => None,
            map @ GenericValue::Map { .. } => Some(map),
            _ => return Err(Error::malformed(what, "metadata is not a map")),
        };
        let result = AggResult::read(&writeable, input, depth)?;
        Ok(Self {
            name,
            metadata,
            result,
        })
    }

    fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        out.string(self.result.writeable_name())?;
        out.string(&self.name)?;
        match &self.metadata {
            None => out.byte(0xFF)?,
            Some(map @ GenericValue::Map { .. }) => map.write(out)?,
            Some(_) => {
                return Err(Error::malformed(
                    "an aggregation result",
                    "metadata is not a map",
                ));
            }
        }
        self.result.write(out, depth)
    }
}

/// Reads sub-aggregations one level below `depth`.
pub(super) fn read_at(input: &mut Input<'_>, depth: usize) -> Result<InternalAggregations, Error> {
    let what = "aggregation results";
    if depth >= MAX_DEPTH {
        return Err(Error::malformed(what, "results nest too deep"));
    }
    // ALLOC: each result takes at least 3 bytes (two strings and a metadata byte); the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
    let count = input.count(3, what)?;
    let mut aggregations = preallocated(count);
    for _ in 0..count {
        aggregations.push(InternalAggregation::read_at(input, depth)?);
    }
    Ok(InternalAggregations { aggregations })
}

/// Writes sub-aggregations at `depth`, refusing what [`read_at`] would.
pub(super) fn write_at(
    aggs: &InternalAggregations,
    out: &mut Output<'_>,
    depth: usize,
) -> Result<(), Error> {
    if depth >= MAX_DEPTH {
        return Err(Error::malformed(
            "aggregation results",
            "results nest too deep",
        ));
    }
    out.count(aggs.aggregations.len())?;
    aggs.aggregations
        .iter()
        .try_for_each(|agg| agg.write(out, depth))
}
