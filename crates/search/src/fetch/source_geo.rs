//! `fields` of a `geo_point`: each point of the `_source` value as GeoJSON
//! or WKT, the doubles the source held and not the doc values' rounding.
//!
//! Ported from `AbstractPointGeometryFieldMapper`'s `valueFetcher`, which
//! reads a field's whole source value (a `[lon, lat]` array is one point) and
//! formats each point as `GeometryFormatterFactory` does: GeoJSON by default,
//! `geojson` or `wkt` by `format`.

use std::io;

use oss_doc::mapping::json::Json;

use super::source_fields::{Found, Out};
use super::source_map::Value;
use crate::mapping::Field;
use crate::template::java_double;

/// A source value as the indexer's JSON.
fn json(v: &Value<'_>) -> Json {
    match v {
        // ALLOC: one member a source object member, bounded by the stored source.
        Value::Object(entries) => Json::Obj(
            entries
                .iter()
                // ALLOC: one key a source member, bounded by the stored source.
                .map(|(k, v)| ((*k).to_owned(), json(v)))
                // ALLOC: one member a source object member, as above.
                .collect(),
        ),
        // ALLOC: one element a source array element, as above.
        Value::Array(items) => Json::Arr(items.iter().map(json).collect()),
        // ALLOC: one string, as above.
        Value::Str(s) => Json::Str((*s).to_owned()),
        // ALLOC: one digest, as above.
        Value::Masked(s) => Json::Str(s.clone()),
        // ALLOC: one number's text, as above.
        Value::Num(t) => Json::Num((*t).to_owned()),
        Value::Bool(b) => Json::Bool(*b),
        Value::Null => Json::Null,
    }
}

fn found_json(found: &Found<'_>) -> Json {
    match found {
        Found::Value(v) => json(v),
        // ALLOC: one element a source array element, bounded by the stored source.
        Found::List(items) => Json::Arr(items.iter().map(found_json).collect()),
    }
}

/// How a `geo_point` field's source values are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeoRead {
    /// The `wkt` format, not GeoJSON.
    pub wkt: bool,
    /// `ignore_z_value`: a third coordinate is dropped, not refused.
    pub ignore_z: bool,
    /// `ignore_malformed`: a malformed value is left out, an out of range one normalized.
    pub ignore_malformed: bool,
}

impl GeoRead {
    /// How `field` reads, as `wkt` or GeoJSON.
    pub fn of(field: &Field, wkt: bool) -> Self {
        Self {
            wkt,
            ignore_z: !field.fetch.strict_z,
            ignore_malformed: field.fetch.ignore_malformed,
        }
    }
}

/// The points of the source value `found`, written as `wkt` or GeoJSON.
pub(super) fn values(found: &Found<'_>, read: GeoRead) -> io::Result<Vec<Out>> {
    let GeoRead {
        wkt,
        ignore_z,
        ignore_malformed,
    } = read;
    let points =
        match oss_doc::document::geo::source_points(&found_json(found), ignore_z, ignore_malformed)
        {
            Ok(points) => points,
            // The indexer left such a value out, so there is none to return.
            // ALLOC: empty.
            Err(_) if ignore_malformed => return Ok(Vec::new()),
            Err(e) => return Err(io::Error::other(e.reason)),
        };
    // ALLOC: one entry a point, bounded by the stored source.
    Ok(points
        .into_iter()
        .map(|(lat, lon)| {
            let (x, y) = (java_double(lon), java_double(lat));
            if wkt {
                // ALLOC: one text a point, bounded by the stored source.
                Out::Text(format!("POINT ({x} {y})"))
            } else {
                // ALLOC: one text a point, as above.
                Out::Raw(format!("{{\"coordinates\":[{x},{y}],\"type\":\"Point\"}}"))
            }
        })
        // ALLOC: one point a value, as above.
        .collect())
}
