//! `composite` results.
//!
//! Ported from `InternalComposite`, `CompositeKey` and `MissingOrder` at
//! 3.10.0. A key is an array of generic values, one a source; a keyword
//! source's value is a `BytesRef` (generic type 21).

use oss_transport::stream::{Input, Output};

use super::wire::{read_count, read_ints, write_ints};
use super::{InternalAggregations, read_at, write_at};
use crate::search::wire::preallocated;
use crate::{DocValueFormat, Error, GenericValue};

/// A `composite` result.
#[derive(Debug, Clone, PartialEq)]
pub struct Composite {
    /// The requested page size.
    pub size: i32,
    /// The sources' names, in order.
    pub source_names: Vec<String>,
    /// One format a source.
    pub formats: Vec<DocValueFormat>,
    /// One sort direction a source: 1 ascending, -1 descending.
    pub reverse_muls: Vec<i32>,
    /// One missing-bucket order a source.
    pub missing_orders: Vec<MissingOrder>,
    /// The buckets, in the order written.
    pub buckets: Vec<CompositeBucket>,
    /// The key to resume after, when the page is full.
    pub after_key: Option<Vec<GenericValue>>,
    /// Whether collection stopped early on an index sort.
    pub early_terminated: bool,
}

/// One `composite` bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct CompositeBucket {
    /// One value a source.
    pub key: Vec<GenericValue>,
    /// The documents in the bucket.
    pub doc_count: i64,
    /// The sub-aggregations.
    pub aggregations: InternalAggregations,
}

/// `MissingOrder`, written by ordinal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissingOrder {
    /// Missing values first, ordinal 0.
    First,
    /// Missing values last, ordinal 1.
    Last,
    /// First ascending, last descending, ordinal 2.
    Default,
}

impl MissingOrder {
    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a missing order";
        Ok(match input.vint(what)? {
            0 => Self::First,
            1 => Self::Last,
            2 => Self::Default,
            other => return Err(Error::unsupported(what, other.to_string())),
        })
    }

    const fn ordinal(self) -> i32 {
        match self {
            Self::First => 0,
            Self::Last => 1,
            Self::Default => 2,
        }
    }
}

fn read_key(input: &mut Input<'_>) -> Result<Vec<GenericValue>, Error> {
    // ALLOC: each value takes at least 1 byte; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
    let count = input.count(1, "a composite key")?;
    let mut values = preallocated(count);
    for _ in 0..count {
        values.push(GenericValue::read(input)?);
    }
    Ok(values)
}

fn write_key(out: &mut Output<'_>, key: &[GenericValue]) -> Result<(), Error> {
    out.count(key.len())?;
    key.iter().try_for_each(|v| v.write(out))
}

impl Composite {
    pub(super) fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let what = "a composite result";
        let size = input.vint(what)?;
        // ALLOC: each name takes at least 1 byte, and is followed by its format; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
        let sources = input.count(2, what)?;
        let mut source_names = preallocated(sources);
        for _ in 0..sources {
            source_names.push(input.string(what)?);
        }
        let mut formats = preallocated(sources);
        for _ in 0..sources {
            formats.push(DocValueFormat::read(input)?);
        }
        let reverse_muls = read_ints(input, what)?;
        // ALLOC: each order takes at least 1 byte; the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
        let orders = input.count(1, what)?;
        let mut missing_orders = preallocated(orders);
        for _ in 0..orders {
            missing_orders.push(MissingOrder::read(input)?);
        }
        // ALLOC: each bucket takes at least 3 bytes (key count, doc count, sub-aggregation count); the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
        let count = input.count(3, what)?;
        let mut buckets = preallocated(count);
        for _ in 0..count {
            buckets.push(CompositeBucket {
                key: read_key(input)?,
                doc_count: read_count(input, what)?,
                aggregations: read_at(input, depth.saturating_add(1))?,
            });
        }
        let after_key = if input.bool(what)? {
            Some(read_key(input)?)
        } else {
            None
        };
        Ok(Self {
            size,
            source_names,
            formats,
            reverse_muls,
            missing_orders,
            buckets,
            after_key,
            early_terminated: input.bool(what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        if self.formats.len() != self.source_names.len() {
            return Err(Error::malformed(
                "a composite result",
                "one format a source",
            ));
        }
        out.vint(self.size)?;
        out.count(self.source_names.len())?;
        for name in &self.source_names {
            out.string(name)?;
        }
        for format in &self.formats {
            format.write(out)?;
        }
        write_ints(out, &self.reverse_muls)?;
        out.count(self.missing_orders.len())?;
        for order in &self.missing_orders {
            out.vint(order.ordinal())?;
        }
        out.count(self.buckets.len())?;
        for b in &self.buckets {
            write_key(out, &b.key)?;
            out.vlong(b.doc_count)?;
            write_at(&b.aggregations, out, depth.saturating_add(1))?;
        }
        out.bool(self.after_key.is_some())?;
        if let Some(key) = &self.after_key {
            write_key(out, key)?;
        }
        out.bool(self.early_terminated)?;
        Ok(())
    }
}
