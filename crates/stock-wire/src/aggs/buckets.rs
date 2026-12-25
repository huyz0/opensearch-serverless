//! Single-bucket results (`filter`, `global`, `missing`, `nested`,
//! `reverse_nested`, the samplers) and `filters`.
//!
//! Ported from `InternalSingleBucketAggregation` and `InternalFilters` at
//! 3.10.0.

use oss_transport::stream::{Input, Output};

use super::wire::read_count;
use super::{InternalAggregations, read_at, write_at};
use crate::Error;
use crate::search::wire::preallocated;

/// One bucket: its doc count and its sub-aggregations.
#[derive(Debug, Clone, PartialEq)]
pub struct SingleBucket {
    /// The documents in the bucket.
    pub doc_count: i64,
    /// The sub-aggregations.
    pub aggregations: InternalAggregations,
}

impl SingleBucket {
    pub(super) fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        Ok(Self {
            doc_count: read_count(input, "a single bucket")?,
            aggregations: read_at(input, depth.saturating_add(1))?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        out.vlong(self.doc_count)?;
        write_at(&self.aggregations, out, depth.saturating_add(1))
    }
}

/// `filters`: `keyed` and one bucket a filter.
#[derive(Debug, Clone, PartialEq)]
pub struct Filters {
    /// Whether the response is keyed.
    pub keyed: bool,
    /// The buckets, in the order written.
    pub buckets: Vec<FiltersBucket>,
}

/// One `filters` bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct FiltersBucket {
    /// The filter's key; anonymous filters have none.
    pub key: Option<String>,
    /// The documents in the bucket.
    pub doc_count: i64,
    /// The sub-aggregations.
    pub aggregations: InternalAggregations,
}

impl Filters {
    pub(super) fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let what = "a filters result";
        let keyed = input.bool(what)?;
        // ALLOC: each bucket takes at least 3 bytes; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
        let count = input.count(3, what)?;
        let mut buckets = preallocated(count);
        for _ in 0..count {
            buckets.push(FiltersBucket {
                key: input.optional_string(what)?,
                doc_count: read_count(input, what)?,
                aggregations: read_at(input, depth.saturating_add(1))?,
            });
        }
        Ok(Self { keyed, buckets })
    }

    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        out.bool(self.keyed)?;
        out.count(self.buckets.len())?;
        for b in &self.buckets {
            out.optional_string(b.key.as_deref())?;
            out.vlong(b.doc_count)?;
            write_at(&b.aggregations, out, depth.saturating_add(1))?;
        }
        Ok(())
    }
}
