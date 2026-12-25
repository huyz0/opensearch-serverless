//! `range`, `date_range` and `geo_distance` results.
//!
//! Ported from `InternalRange` at 3.10.0; `InternalDateRange` and
//! `InternalGeoDistance` read and write the same fields under their own
//! writeable names.

use oss_transport::stream::{Input, Output};

use super::wire::{read_count, read_double, write_double};
use super::{InternalAggregations, read_at, write_at};
use crate::search::wire::preallocated;
use crate::{DocValueFormat, Error};

/// A range result.
#[derive(Debug, Clone, PartialEq)]
pub struct Range {
    /// How bounds render.
    pub format: DocValueFormat,
    /// Whether the response is keyed.
    pub keyed: bool,
    /// The buckets, in the order written.
    pub buckets: Vec<RangeBucket>,
}

/// One range bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct RangeBucket {
    /// The bucket's key, given or generated.
    pub key: String,
    /// The lower bound, inclusive; negative infinity when open.
    pub from: f64,
    /// The upper bound, exclusive; positive infinity when open.
    pub to: f64,
    /// The documents in the bucket.
    pub doc_count: i64,
    /// The sub-aggregations.
    pub aggregations: InternalAggregations,
}

impl Range {
    pub(super) fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let what = "a range result";
        let format = DocValueFormat::read(input)?;
        let keyed = input.bool(what)?;
        // ALLOC: each bucket takes at least 19 bytes (key, two doubles, count, sub-aggregation count); the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
        let count = input.count(19, what)?;
        let mut buckets = preallocated(count);
        for _ in 0..count {
            buckets.push(RangeBucket {
                key: input.string(what)?,
                from: read_double(input, what)?,
                to: read_double(input, what)?,
                doc_count: read_count(input, what)?,
                aggregations: read_at(input, depth.saturating_add(1))?,
            });
        }
        Ok(Self {
            format,
            keyed,
            buckets,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        self.format.write(out)?;
        out.bool(self.keyed)?;
        out.count(self.buckets.len())?;
        for b in &self.buckets {
            out.string(&b.key)?;
            write_double(out, b.from)?;
            write_double(out, b.to)?;
            out.vlong(b.doc_count)?;
            write_at(&b.aggregations, out, depth.saturating_add(1))?;
        }
        Ok(())
    }
}
