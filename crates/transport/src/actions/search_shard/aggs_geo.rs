//! The `geo_distance` aggregation of a forwarded search:
//! `GeoDistanceAggregationBuilder.innerWriteTo`'s own fields (the origin, the
//! ranges as `GeoDistanceAggregationBuilder.Range.writeTo` writes them, `keyed`,
//! the distance type and the unit).

use super::Refusal;
use super::aggs_range::{RangeAsk, RangesRequest};
use crate::error::WireError;
use crate::stream::{Input, Output};

/// The most ranges one aggregation may carry.
const MAX_RANGES: usize = 128;

/// The units `DistanceUnit` lists, in its ordinal order, with the name the
/// body's `unit` takes for each.
const UNITS: [&str; 9] = ["in", "yd", "ft", "km", "NM", "mm", "cm", "mi", "m"];

/// What a `geo_distance` asks beyond its field and ranges.
#[derive(Debug, Clone, PartialEq)]
pub struct GeoDistanceRequest {
    /// The origin's latitude.
    pub lat: f64,
    /// The origin's longitude.
    pub lon: f64,
    /// `distance_type`: `plane` rather than `arc`.
    pub plane: bool,
    /// The unit as `DistanceUnit`'s ordinal.
    pub unit: u8,
}

impl GeoDistanceRequest {
    /// The unit's name in a search body.
    pub fn unit_name(&self) -> &'static str {
        UNITS.get(usize::from(self.unit)).copied().unwrap_or("m")
    }

    /// The distance type's name in a search body.
    pub fn distance_type(&self) -> &'static str {
        if self.plane { "plane" } else { "arc" }
    }
}

/// Reads the fields after a `geo_distance` builder's values-source fields.
///
/// # Errors
///
/// [`Refusal`] for malformed bytes, an unknown distance type or unit, or more
/// ranges than are served.
pub fn read(input: &mut Input<'_>) -> Result<(GeoDistanceRequest, RangesRequest), Refusal> {
    let lat = f64::from_bits(input.long("an origin latitude")?.cast_unsigned());
    let lon = f64::from_bits(input.long("an origin longitude")?.cast_unsigned());
    let count = usize::try_from(input.vint("ranges")?)
        .ok()
        .filter(|n| *n <= MAX_RANGES)
        .ok_or(Refusal::TooLarge("ranges"))?;
    // ALLOC: one range each, at most MAX_RANGES.
    let mut ranges = Vec::with_capacity(count);
    for _ in 0..count {
        let key = input.optional_string("a range key")?;
        let from = f64::from_bits(input.long("a range lower bound")?.cast_unsigned());
        let to = f64::from_bits(input.long("a range upper bound")?.cast_unsigned());
        ranges.push(RangeAsk {
            key,
            from,
            from_text: None,
            to,
            to_text: None,
        });
    }
    let keyed = input.bool("keyed")?;
    let plane = match input.vint("a distance type")? {
        0 => true,
        1 => false,
        _ => return Err(Refusal::Unsupported("an unknown distance type")),
    };
    let unit = input.byte("a distance unit")?;
    if usize::from(unit) >= UNITS.len() {
        return Err(Refusal::Unsupported("an unknown distance unit"));
    }
    Ok((
        GeoDistanceRequest {
            lat,
            lon,
            plane,
            unit,
        },
        RangesRequest { ranges, keyed },
    ))
}

/// Writes `geo` and `r` after a `geo_distance` builder's values-source
/// fields.
///
/// # Errors
///
/// [`WireError::TooLarge`] past the writer's limit.
pub fn write(
    geo: &GeoDistanceRequest,
    r: &RangesRequest,
    out: &mut Output<'_>,
) -> Result<(), WireError> {
    out.bytes(&geo.lat.to_bits().to_be_bytes())?;
    out.bytes(&geo.lon.to_bits().to_be_bytes())?;
    out.count(r.ranges.len())?;
    for a in &r.ranges {
        out.optional_string(a.key.as_deref())?;
        out.bytes(&a.from.to_bits().to_be_bytes())?;
        out.bytes(&a.to.to_bits().to_be_bytes())?;
    }
    out.bool(r.keyed)?;
    out.vint(i32::from(!geo.plane))?;
    out.byte(geo.unit)
}
