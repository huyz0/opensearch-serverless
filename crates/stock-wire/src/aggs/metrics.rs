//! The numeric and geo metric results with plain fields.
//!
//! Ported from `InternalMin`, `InternalMax`, `InternalSum`, `InternalAvg`,
//! `InternalStats`, `InternalExtendedStats`, `InternalWeightedAvg` and
//! `InternalGeoCentroid` in `server/.../search/aggregations/metrics/`, and
//! `InternalGeoBounds` in `modules/geo/`, at 3.10.0.

use oss_transport::stream::{Input, Output};

use super::wire::{read_count, read_double, write_double};
use crate::{DocValueFormat, Error};

/// `min`, `max` or `sum`: a format and one double.
#[derive(Debug, Clone, PartialEq)]
pub struct SingleValue {
    /// How the value renders.
    pub format: DocValueFormat,
    /// The value; `min` and `max` hold an infinity when no document had one.
    pub value: f64,
}

impl SingleValue {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        Ok(Self {
            format: DocValueFormat::read(input)?,
            value: read_double(input, "a metric value")?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.format.write(out)?;
        write_double(out, self.value)
    }
}

/// `avg`: a format, the sum and the count.
#[derive(Debug, Clone, PartialEq)]
pub struct Avg {
    /// How the value renders.
    pub format: DocValueFormat,
    /// The sum of the values.
    pub sum: f64,
    /// How many values.
    pub count: i64,
}

impl Avg {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "an avg result";
        Ok(Self {
            format: DocValueFormat::read(input)?,
            sum: read_double(input, what)?,
            count: read_count(input, what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.format.write(out)?;
        write_double(out, self.sum)?;
        out.vlong(self.count)?;
        Ok(())
    }
}

/// `stats`: a format, the count, min, max and sum.
#[derive(Debug, Clone, PartialEq)]
pub struct Stats {
    /// How the values render.
    pub format: DocValueFormat,
    /// How many values.
    pub count: i64,
    /// The least value.
    pub min: f64,
    /// The greatest value.
    pub max: f64,
    /// The sum.
    pub sum: f64,
}

impl Stats {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a stats result";
        Ok(Self {
            format: DocValueFormat::read(input)?,
            count: read_count(input, what)?,
            min: read_double(input, what)?,
            max: read_double(input, what)?,
            sum: read_double(input, what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.format.write(out)?;
        out.vlong(self.count)?;
        for v in [self.min, self.max, self.sum] {
            write_double(out, v)?;
        }
        Ok(())
    }
}

/// `extended_stats`: the stats, then the sum of squares and sigma.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtendedStats {
    /// The plain stats.
    pub stats: Stats,
    /// The sum of the squares.
    pub sum_of_sqrs: f64,
    /// The request's `sigma`.
    pub sigma: f64,
}

impl ExtendedStats {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "an extended stats result";
        Ok(Self {
            stats: Stats::read(input)?,
            sum_of_sqrs: read_double(input, what)?,
            sigma: read_double(input, what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.stats.write(out)?;
        write_double(out, self.sum_of_sqrs)?;
        write_double(out, self.sigma)
    }
}

/// `weighted_avg`: a format, the weighted sum and the total weight.
#[derive(Debug, Clone, PartialEq)]
pub struct WeightedAvg {
    /// How the value renders.
    pub format: DocValueFormat,
    /// The sum of value times weight.
    pub sum: f64,
    /// The sum of the weights.
    pub weight: f64,
}

impl WeightedAvg {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a weighted avg result";
        Ok(Self {
            format: DocValueFormat::read(input)?,
            sum: read_double(input, what)?,
            weight: read_double(input, what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.format.write(out)?;
        write_double(out, self.sum)?;
        write_double(out, self.weight)
    }
}

/// `geo_centroid`: the count and, when any point was seen, the centroid.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoCentroid {
    /// How many points.
    pub count: i64,
    /// The centroid as latitude and longitude.
    pub centroid: Option<(f64, f64)>,
}

impl GeoCentroid {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a geo centroid result";
        let count = read_count(input, what)?;
        let centroid = if input.bool(what)? {
            Some((read_double(input, what)?, read_double(input, what)?))
        } else {
            None
        };
        Ok(Self { count, centroid })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        out.vlong(self.count)?;
        out.bool(self.centroid.is_some())?;
        if let Some((lat, lon)) = self.centroid {
            write_double(out, lat)?;
            write_double(out, lon)?;
        }
        Ok(())
    }
}

/// `geo_bounds`: the six edges and whether longitudes may wrap.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoBounds {
    /// The greatest latitude.
    pub top: f64,
    /// The least latitude.
    pub bottom: f64,
    /// The least non-negative longitude.
    pub pos_left: f64,
    /// The greatest non-negative longitude.
    pub pos_right: f64,
    /// The least negative longitude.
    pub neg_left: f64,
    /// The greatest negative longitude.
    pub neg_right: f64,
    /// The request's `wrap_longitude`.
    pub wrap_longitude: bool,
}

impl GeoBounds {
    pub(super) fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let what = "a geo bounds result";
        Ok(Self {
            top: read_double(input, what)?,
            bottom: read_double(input, what)?,
            pos_left: read_double(input, what)?,
            pos_right: read_double(input, what)?,
            neg_left: read_double(input, what)?,
            neg_right: read_double(input, what)?,
            wrap_longitude: input.bool(what)?,
        })
    }

    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        for v in [
            self.top,
            self.bottom,
            self.pos_left,
            self.pos_right,
            self.neg_left,
            self.neg_right,
        ] {
            write_double(out, v)?;
        }
        out.bool(self.wrap_longitude)?;
        Ok(())
    }
}
