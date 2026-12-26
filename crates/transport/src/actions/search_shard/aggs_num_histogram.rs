//! The numeric `histogram` aggregation of a forwarded search:
//! `HistogramAggregationBuilder`'s own fields, and the shard's
//! `InternalHistogram` answering it (3.10.0).

use super::Refusal;
use super::aggs::write_format;
use super::aggs_terms::{OrderSpec, SubAnswer};
use crate::error::WireError;
use crate::stream::{Input, Output};

/// `DoubleBounds`: each end, when given.
pub type Bounds = (Option<f64>, Option<f64>);

/// What a `histogram` asks beyond its field.
#[derive(Debug, Clone, PartialEq)]
pub struct HistogramRequest {
    /// `order`.
    pub order: OrderSpec,
    /// `keyed`.
    pub keyed: bool,
    /// `min_doc_count`.
    pub min_doc_count: i64,
    /// `interval`.
    pub interval: f64,
    /// `offset`.
    pub offset: f64,
    /// `extended_bounds`.
    pub extended_bounds: Option<Bounds>,
    /// `hard_bounds`.
    pub hard_bounds: Option<Bounds>,
}

fn double(input: &mut Input<'_>, what: &'static str) -> Result<f64, Refusal> {
    Ok(f64::from_bits(input.long(what)?.cast_unsigned()))
}

fn optional_double(input: &mut Input<'_>, what: &'static str) -> Result<Option<f64>, Refusal> {
    if input.bool(what)? {
        return double(input, what).map(Some);
    }
    Ok(None)
}

fn bounds(input: &mut Input<'_>, what: &'static str) -> Result<Option<Bounds>, Refusal> {
    if !input.bool(what)? {
        return Ok(None);
    }
    Ok(Some((
        optional_double(input, what)?,
        optional_double(input, what)?,
    )))
}

fn write_double(out: &mut Output<'_>, v: f64) -> Result<(), WireError> {
    out.bytes(&v.to_bits().to_be_bytes())
}

fn write_bounds(out: &mut Output<'_>, b: Option<Bounds>) -> Result<(), WireError> {
    let Some((min, max)) = b else {
        return out.bool(false);
    };
    out.bool(true)?;
    for end in [min, max] {
        out.bool(end.is_some())?;
        if let Some(v) = end {
            write_double(out, v)?;
        }
    }
    Ok(())
}

/// Reads the fields after a `histogram` builder's values-source fields
/// (`HistogramAggregationBuilder(StreamInput)`).
///
/// # Errors
///
/// [`Refusal`] for malformed bytes or an order this node does not run.
pub fn read(input: &mut Input<'_>) -> Result<HistogramRequest, Refusal> {
    Ok(HistogramRequest {
        order: OrderSpec::read(input)?,
        keyed: input.bool("keyed")?,
        min_doc_count: input.vlong("min doc count")?,
        interval: double(input, "an interval")?,
        offset: double(input, "an offset")?,
        extended_bounds: bounds(input, "extended bounds")?,
        hard_bounds: bounds(input, "hard bounds")?,
    })
}

/// Writes `h` after a `histogram` builder's values-source fields
/// (`HistogramAggregationBuilder.innerWriteTo`).
///
/// # Errors
///
/// [`WireError::TooLarge`] past the writer's limit.
pub fn write(h: &HistogramRequest, out: &mut Output<'_>) -> Result<(), WireError> {
    h.order.write(out)?;
    out.bool(h.keyed)?;
    out.vlong(h.min_doc_count)?;
    write_double(out, h.interval)?;
    write_double(out, h.offset)?;
    write_bounds(out, h.extended_bounds)?;
    write_bounds(out, h.hard_bounds)
}

/// `InternalHistogram.EmptyBucketInfo`, written when `min_doc_count` is 0.
#[derive(Debug, Clone, PartialEq)]
pub struct HistogramEmpty {
    /// The interval.
    pub interval: f64,
    /// The offset.
    pub offset: f64,
    /// `extended_bounds`' lower end, positive infinity when none.
    pub min_bound: f64,
    /// `extended_bounds`' upper end, negative infinity when none.
    pub max_bound: f64,
    /// What each sub-aggregation holds for an empty bucket.
    pub subs: Vec<SubAnswer>,
}

/// A shard's `InternalHistogram`.
#[derive(Debug, Clone, PartialEq)]
pub struct HistogramAnswer {
    /// The order asked for.
    pub order: OrderSpec,
    /// `min_doc_count`.
    pub min_doc_count: i64,
    /// The empty-bucket info; the answer is refused without it when
    /// `min_doc_count` is 0.
    pub empty: Option<HistogramEmpty>,
    /// `keyed`.
    pub keyed: bool,
    /// The buckets' keys, ascending.
    pub keys: Vec<f64>,
    /// The buckets' document counts, one a key.
    pub counts: Vec<i64>,
    /// The buckets' sub-aggregation results, one list a key; empty without
    /// sub-aggregations.
    pub subs: Vec<Vec<SubAnswer>>,
}

fn write_subs(subs: &[SubAnswer], out: &mut Output<'_>) -> Result<(), WireError> {
    out.count(subs.len())?;
    for s in subs {
        super::aggs::write_one(&s.name, &s.value, s.date, out)?;
    }
    Ok(())
}

impl HistogramAnswer {
    /// `InternalHistogram.doWriteTo`, with the format of a date field when
    /// `date`, else `raw`.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit, and
    /// [`WireError::Malformed`] for a minimum of 0 without empty-bucket info,
    /// or counts or sub-aggregation lists not one a key.
    pub fn write(&self, date: bool, out: &mut Output<'_>) -> Result<(), WireError> {
        self.order.write(out)?;
        out.vlong(self.min_doc_count)?;
        if self.min_doc_count == 0 {
            let e = self.empty.as_ref().ok_or_else(|| {
                WireError::malformed("a histogram", "a minimum of 0 without empty-bucket info")
            })?;
            for v in [e.interval, e.offset, e.min_bound, e.max_bound] {
                write_double(out, v)?;
            }
            write_subs(&e.subs, out)?;
        }
        if self.counts.len() != self.keys.len()
            || !(self.subs.is_empty() || self.subs.len() == self.keys.len())
        {
            return Err(WireError::malformed(
                "a histogram",
                "a count, and a sub-aggregation list when any, not one a key",
            ));
        }
        write_format(out, date)?;
        out.bool(self.keyed)?;
        out.count(self.keys.len())?;
        for (i, (key, count)) in self.keys.iter().zip(&self.counts).enumerate() {
            write_double(out, *key)?;
            out.vlong(*count)?;
            write_subs(self.subs.get(i).map_or(&[][..], Vec::as_slice), out)?;
        }
        Ok(())
    }
}
