//! The `geo_distance` aggregation's body: `GeoDistanceAggregationBuilder`'s
//! `ObjectParser` (`field`, `missing`, `origin`, `unit`, `distance_type`,
//! `keyed` and `ranges`) and `RangeAggregator.Range.PARSER`, at OpenSearch
//! 3.10.0. It counts like a `range` over each document's distance from the
//! origin in the unit asked for, so its ranges are a [`RangeSpec`] and its
//! result a `range`'s.

use crate::aggs::bucket::range::RangeSpec;
use crate::aggs::bucket::range_parse::parse_ranges_of;
use crate::dsl::error::DslError;
use crate::dsl::queries::geo_bounding_box::{Corner, corner_point};
use crate::dsl::queries::geo_distance::unit_meters;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, suggest};

/// Every key `geo_distance` declares, the origin's aliases last.
const KEYS: &[&str] = &[
    "field",
    "missing",
    "value_type",
    "format",
    "script",
    "keyed",
    "ranges",
    "origin",
    "center",
    "point",
    "por",
    "unit",
    "distance_type",
];

/// What a `geo_distance` measures from: the origin, the unit of the ranges and
/// of the distances, and the distance's kind.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GeoDistanceSpec {
    /// The origin as `(lat, lon)`.
    pub origin: (f64, f64),
    /// The metres in one unit of the ranges.
    pub unit_meters: f64,
    /// `distance_type: plane` rather than `arc`.
    pub plane: bool,
    /// `missing`: the point a document without one is measured as having.
    pub missing: Option<(f64, f64)>,
}

/// The field and options of a `geo_distance` body, the parser on its start.
/// `spec.geo` holds what it measures from.
pub fn parse_geo_distance_body(
    p: &mut Parser<'_>,
    name: &str,
) -> Result<(String, RangeSpec), DslError> {
    let mut field: Option<String> = None;
    let mut spec = RangeSpec::default();
    let (mut origin, mut missing) = (None, None);
    let (mut unit, mut plane) = (1.0, false);
    let mut key = "";
    let mut key_at = p.location();
    loop {
        let kind = match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                key = p.text();
                key_at = p.location();
                continue;
            }
            Some(kind) => kind,
        };
        if !KEYS.contains(&key) {
            return Err(DslError::xcontent(
                key_at,
                // ALLOC: error path; one message.
                &format!("[geo_distance] unknown field [{key}]{}", suggest(key, KEYS)),
                None,
            ));
        }
        if matches!(key, "value_type" | "format" | "script") {
            // ALLOC: error path; one message.
            return Err(DslError::unsupported(&format!(
                "the [geo_distance] aggregation's [{key}]"
            )));
        }
        let failed = |p: &Parser<'_>, what: &str, cause: DslError| {
            DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!("[geo_distance] failed to parse field [{what}]"),
                Some(cause),
            )
        };
        match key {
            "field" | "unit" | "distance_type" if kind != Kind::String => {
                return Err(DslError::xcontent(
                    p.location(),
                    // ALLOC: error path; one message.
                    &format!(
                        "[geo_distance] {key} doesn't support values of type: {}",
                        kind.name()
                    ),
                    None,
                ));
            }
            // ALLOC: one field name an aggregation, bounded by the body's recording.
            "field" => field = Some(p.text().to_owned()),
            "keyed" => {
                spec.keyed = bool_value(p).map_err(|cause| failed(p, "keyed", cause))?;
            }
            "unit" => unit = unit_meters(p.text()).map_err(|cause| failed(p, "unit", cause))?,
            "distance_type" => {
                plane = match p.text().to_lowercase().as_str() {
                    "arc" => false,
                    "plane" => true,
                    other => {
                        return Err(failed(
                            p,
                            "distance_type",
                            // ALLOC: error path; one message.
                            DslError::illegal(format!("No geo distance for [{other}]")),
                        ));
                    }
                }
            }
            "ranges" => parse_ranges_of(p, kind, &mut spec.ranges, "geo_distance")?,
            "missing" => {
                missing = Some(
                    corner_point(p, Corner::BottomLeft)
                        .map_err(|cause| failed(p, "missing", cause))?,
                );
            }
            _ => {
                origin = Some(
                    corner_point(p, Corner::BottomLeft)
                        .map_err(|cause| failed(p, "origin", cause))?,
                );
            }
        }
    }
    let field = field.ok_or_else(|| {
        DslError::illegal("Required one of fields [field, script], but none were specified. ")
    })?;
    let origin = origin.ok_or_else(|| {
        DslError::illegal(
            // ALLOC: error path; one message.
            format!("Aggregation [{name}] must define an [origin]."),
        )
    })?;
    spec.ranges.sort_by(|a, b| {
        a.from
            .total_cmp(&b.from)
            .then_with(|| a.to.total_cmp(&b.to))
    });
    spec.geo = Some(GeoDistanceSpec {
        origin,
        unit_meters: unit,
        plane,
        missing,
    });
    Ok((field, spec))
}
