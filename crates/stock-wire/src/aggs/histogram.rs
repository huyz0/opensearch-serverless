//! `histogram` and `date_histogram` results, with the date rounding their
//! empty-bucket info carries.
//!
//! Ported from `InternalHistogram`, `InternalDateHistogram`, `LongBounds`
//! and `common/Rounding.java` (`read`, `writeTo`) at 3.10.0. The empty-
//! bucket info is on the wire exactly when `min_doc_count` is 0.

use oss_transport::stream::{Input, Output};

use super::order::BucketOrder;
use super::wire::{read_count, read_double, read_optional_long, write_double, write_optional_long};
use super::{InternalAggregations, read_at, write_at};
use crate::search::wire::preallocated;
use crate::{DocValueFormat, Error};

/// A `histogram` result.
#[derive(Debug, Clone, PartialEq)]
pub struct Histogram {
    /// The bucket order.
    pub order: BucketOrder,
    /// The requested `min_doc_count`.
    pub min_doc_count: i64,
    /// What the reduce needs to fill empty buckets; present exactly when
    /// `min_doc_count` is 0.
    pub empty_buckets: Option<HistogramEmptyBuckets>,
    /// How keys render.
    pub format: DocValueFormat,
    /// Whether the response is keyed.
    pub keyed: bool,
    /// The buckets, in the order written.
    pub buckets: Vec<HistogramBucket>,
}

/// `InternalHistogram.EmptyBucketInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct HistogramEmptyBuckets {
    /// The interval.
    pub interval: f64,
    /// The offset.
    pub offset: f64,
    /// The extended bounds' lower end.
    pub min_bound: f64,
    /// The extended bounds' upper end.
    pub max_bound: f64,
    /// The sub-aggregations an empty bucket carries.
    pub aggregations: InternalAggregations,
}

/// One `histogram` bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct HistogramBucket {
    /// The bucket's key.
    pub key: f64,
    /// The documents in the bucket.
    pub doc_count: i64,
    /// The sub-aggregations.
    pub aggregations: InternalAggregations,
}

/// A `date_histogram` result.
#[derive(Debug, Clone, PartialEq)]
pub struct DateHistogram {
    /// The bucket order.
    pub order: BucketOrder,
    /// The requested `min_doc_count`.
    pub min_doc_count: i64,
    /// Present exactly when `min_doc_count` is 0.
    pub empty_buckets: Option<DateEmptyBuckets>,
    /// The offset in milliseconds.
    pub offset: i64,
    /// How keys render.
    pub format: DocValueFormat,
    /// Whether the response is keyed.
    pub keyed: bool,
    /// The buckets, in the order written.
    pub buckets: Vec<DateHistogramBucket>,
}

/// `InternalDateHistogram.EmptyBucketInfo`.
#[derive(Debug, Clone, PartialEq)]
pub struct DateEmptyBuckets {
    /// The rounding that steps from one bucket to the next.
    pub rounding: Rounding,
    /// The sub-aggregations an empty bucket carries.
    pub aggregations: InternalAggregations,
    /// The extended or hard bounds, when given.
    pub bounds: Option<LongBounds>,
}

/// `LongBounds`: bounds as millis, and as the strings the request gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LongBounds {
    /// The lower bound.
    pub min: Option<i64>,
    /// The upper bound.
    pub max: Option<i64>,
    /// The lower bound as given.
    pub min_as_str: Option<String>,
    /// The upper bound as given.
    pub max_as_str: Option<String>,
}

/// One `date_histogram` bucket.
#[derive(Debug, Clone, PartialEq)]
pub struct DateHistogramBucket {
    /// The bucket's key in epoch milliseconds.
    pub key: i64,
    /// The documents in the bucket.
    pub doc_count: i64,
    /// The sub-aggregations.
    pub aggregations: InternalAggregations,
}

/// `Rounding`, one variant a rounding id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rounding {
    /// Id 1: a calendar unit (`DateTimeUnit` id 1 week to 8 second) in a
    /// zone.
    TimeUnit {
        /// `DateTimeUnit`'s id.
        unit: u8,
        /// The zone id.
        zone: String,
    },
    /// Id 2: a fixed interval in milliseconds, in a zone.
    TimeInterval {
        /// The interval.
        interval: i64,
        /// The zone id.
        zone: String,
    },
    /// Id 3: a time unit or interval rounding shifted by an offset.
    Offset {
        /// The rounding shifted, never itself an offset rounding.
        delegate: Box<Rounding>,
        /// The offset in milliseconds.
        offset: i64,
    },
}

impl Rounding {
    /// `Rounding.read`.
    ///
    /// # Errors
    ///
    /// [`Error::Unsupported`] for an unknown rounding id or an offset
    /// rounding around another; a wire error for an unknown unit or bytes
    /// that end early.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        read_rounding(input, true)
    }

    /// `Rounding.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit, or an offset rounding around another.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        match self {
            Self::TimeUnit { unit, zone } => {
                if !(1..=8).contains(unit) {
                    return Err(Error::malformed("a rounding", "an unknown date time unit"));
                }
                out.byte(1)?;
                out.byte(*unit)?;
                out.string(zone)?;
            }
            Self::TimeInterval { interval, zone } => {
                if *interval <= 0 {
                    return Err(Error::malformed("a rounding", "an interval is positive"));
                }
                out.byte(2)?;
                out.vlong(*interval)?;
                out.string(zone)?;
            }
            Self::Offset { delegate, offset } => {
                if matches!(**delegate, Self::Offset { .. }) {
                    return Err(Error::unsupported("a rounding", "a nested offset rounding"));
                }
                out.byte(3)?;
                delegate.write(out)?;
                out.zlong(*offset)?;
            }
        }
        Ok(())
    }
}

fn read_rounding(input: &mut Input<'_>, offset_allowed: bool) -> Result<Rounding, Error> {
    let what = "a rounding";
    Ok(match input.byte(what)? {
        1 => {
            let unit = input.byte(what)?;
            if !(1..=8).contains(&unit) {
                return Err(Error::malformed(what, "an unknown date time unit"));
            }
            Rounding::TimeUnit {
                unit,
                zone: input.string(what)?,
            }
        }
        2 => {
            let interval = input.vlong(what)?;
            if interval <= 0 {
                return Err(Error::malformed(what, "an interval is positive"));
            }
            Rounding::TimeInterval {
                interval,
                zone: input.string(what)?,
            }
        }
        3 if offset_allowed => Rounding::Offset {
            delegate: Box::new(read_rounding(input, false)?),
            offset: input.zlong(what)?,
        },
        3 => return Err(Error::unsupported(what, "a nested offset rounding")),
        other => return Err(Error::unsupported(what, other.to_string())),
    })
}

impl LongBounds {
    fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "histogram bounds";
        Ok(Self {
            min: read_optional_long(input, what)?,
            max: read_optional_long(input, what)?,
            min_as_str: input.optional_string(what)?,
            max_as_str: input.optional_string(what)?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        write_optional_long(out, self.min)?;
        write_optional_long(out, self.max)?;
        out.optional_string(self.min_as_str.as_deref())?;
        out.optional_string(self.max_as_str.as_deref())?;
        Ok(())
    }
}

const EMPTY_MISMATCH: &str = "empty-bucket info is present exactly when min_doc_count is 0";

impl Histogram {
    pub(super) fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let what = "a histogram result";
        let order = BucketOrder::read(input)?;
        let min_doc_count = read_count(input, what)?;
        let empty_buckets = if min_doc_count == 0 {
            Some(HistogramEmptyBuckets {
                interval: read_double(input, what)?,
                offset: read_double(input, what)?,
                min_bound: read_double(input, what)?,
                max_bound: read_double(input, what)?,
                aggregations: read_at(input, depth.saturating_add(1))?,
            })
        } else {
            None
        };
        let format = DocValueFormat::read(input)?;
        let keyed = input.bool(what)?;
        // ALLOC: each bucket takes at least 10 bytes (key, count, sub-aggregation count); the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
        let count = input.count(10, what)?;
        let mut buckets = preallocated(count);
        for _ in 0..count {
            buckets.push(HistogramBucket {
                key: read_double(input, what)?,
                doc_count: read_count(input, what)?,
                aggregations: read_at(input, depth.saturating_add(1))?,
            });
        }
        Ok(Self {
            order,
            min_doc_count,
            empty_buckets,
            format,
            keyed,
            buckets,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        self.order.write(out)?;
        out.vlong(self.min_doc_count)?;
        match (&self.empty_buckets, self.min_doc_count == 0) {
            (Some(e), true) => {
                for v in [e.interval, e.offset, e.min_bound, e.max_bound] {
                    write_double(out, v)?;
                }
                write_at(&e.aggregations, out, depth.saturating_add(1))?;
            }
            (None, false) => {}
            _ => return Err(Error::malformed("a histogram result", EMPTY_MISMATCH)),
        }
        self.format.write(out)?;
        out.bool(self.keyed)?;
        out.count(self.buckets.len())?;
        for b in &self.buckets {
            write_double(out, b.key)?;
            out.vlong(b.doc_count)?;
            write_at(&b.aggregations, out, depth.saturating_add(1))?;
        }
        Ok(())
    }
}

impl DateHistogram {
    pub(super) fn read(input: &mut Input<'_>, depth: usize) -> Result<Self, Error> {
        let what = "a date histogram result";
        let order = BucketOrder::read(input)?;
        let min_doc_count = read_count(input, what)?;
        let empty_buckets = if min_doc_count == 0 {
            let rounding = Rounding::read(input)?;
            let aggregations = read_at(input, depth.saturating_add(1))?;
            let bounds = if input.bool(what)? {
                Some(LongBounds::read(input)?)
            } else {
                None
            };
            Some(DateEmptyBuckets {
                rounding,
                aggregations,
                bounds,
            })
        } else {
            None
        };
        let offset = input.long(what)?;
        let format = DocValueFormat::read(input)?;
        let keyed = input.bool(what)?;
        // ALLOC: each bucket takes at least 10 bytes (key, count, sub-aggregation count); the count is checked against the bytes left; at most 16 are reserved up front (`preallocated`).
        let count = input.count(10, what)?;
        let mut buckets = preallocated(count);
        for _ in 0..count {
            buckets.push(DateHistogramBucket {
                key: input.long(what)?,
                doc_count: read_count(input, what)?,
                aggregations: read_at(input, depth.saturating_add(1))?,
            });
        }
        Ok(Self {
            order,
            min_doc_count,
            empty_buckets,
            offset,
            format,
            keyed,
            buckets,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>, depth: usize) -> Result<(), Error> {
        self.order.write(out)?;
        out.vlong(self.min_doc_count)?;
        match (&self.empty_buckets, self.min_doc_count == 0) {
            (Some(e), true) => {
                e.rounding.write(out)?;
                write_at(&e.aggregations, out, depth.saturating_add(1))?;
                out.bool(e.bounds.is_some())?;
                if let Some(bounds) = &e.bounds {
                    bounds.write(out)?;
                }
            }
            (None, false) => {}
            _ => return Err(Error::malformed("a date histogram result", EMPTY_MISMATCH)),
        }
        out.long(self.offset)?;
        self.format.write(out)?;
        out.bool(self.keyed)?;
        out.count(self.buckets.len())?;
        for b in &self.buckets {
            out.long(b.key)?;
            out.vlong(b.doc_count)?;
            write_at(&b.aggregations, out, depth.saturating_add(1))?;
        }
        Ok(())
    }
}
