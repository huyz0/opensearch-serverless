//! `distance_feature`: every document with a value in a `date` or
//! `geo_point` field, scored by how close the value is to an origin.
//!
//! Ported from `DistanceFeatureQueryBuilder`'s parser and `doToQuery`
//! (server/src/main/java/org/opensearch/index/query/DistanceFeatureQueryBuilder.java),
//! `DateFieldType.distanceFeatureQuery` and `GeoPointFieldType.distanceFeatureQuery`
//! (server/src/main/java/org/opensearch/index/mapper/), at OpenSearch 3.10.0.
//! The engine's `LongDistanceFeatureQuery` and `LatLonPointDistanceFeatureQuery`
//! score `pivot / (pivot + distance)`.

use std::sync::Arc;

use lucene_search::Clause;
use lucene_search::document::geo::lat_lon_point;
use lucene_search::document::long_field;
use lucene_search::extended_query::{DocumentClause, ExtendedQuery};

use super::More;
use super::geo_bounding_box::{Corner, corner_point, string_corner};
use super::geo_distance::{engine_refusal, parse_distance};
use crate::aggs::bucket::date_histogram_parse::time_value_millis;
use crate::aggs::metric::long_value::long_value;
use crate::date_math;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, name_value, suggest};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, match_none, unsupported};
use crate::mapping::FieldType;

/// The fields `distance_feature`'s parser declares.
const DECLARED: [&str; 5] = ["field", "origin", "pivot", "boost", "_name"];

/// `DistanceFeatureQueryBuilder.Origin`.
#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    /// A number, read as `parser.longValue()`.
    Long(i64),
    /// A string: a date, date math, or a geo point's text.
    Text(String),
    /// A geo point given as an object or an array: latitude, longitude.
    Point(f64, f64),
}

/// A parsed `distance_feature` query.
#[derive(Clone, Debug, PartialEq)]
pub struct DistanceFeature {
    /// `field`.
    pub field: String,
    /// `origin`.
    pub origin: Origin,
    /// `pivot`, as written.
    pub pivot: String,
}

fn type_error(p: &Parser<'_>, name: &str, kind: Option<Kind>) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!(
            "[distance_feature] {name} doesn't support values of type: {}",
            kind.map_or("null", Kind::name)
        ),
        None,
    )
}

/// `[distance_feature] failed to parse field [<name>]`, caused by `cause`,
/// as `ObjectParser.parseValue` wraps a field parser's failure.
fn failed(p: &Parser<'_>, name: &str, cause: DslError) -> DslError {
    DslError::xcontent(
        p.location(),
        // ALLOC: error path; one message.
        &format!("[distance_feature] failed to parse field [{name}]"),
        Some(cause),
    )
}

/// The `ConstructingObjectParser` of `distance_feature`: on the query
/// object's start, ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let (mut field, mut origin, mut pivot) = (None, None, None);
    let mut boost = 1.0;
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let name = p.text();
        if !DECLARED.contains(&name) {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[distance_feature] unknown field [{name}]{}",
                    suggest(name, &DECLARED)
                ),
                None,
            ));
        }
        let kind = p.next_token();
        match (name, kind) {
            // ALLOC: one name a query.
            ("field", Some(Kind::String)) => field = Some(p.text().to_owned()),
            // ALLOC: one pivot a query.
            ("pivot", Some(Kind::String)) => pivot = Some(p.text().to_owned()),
            ("origin", Some(Kind::Number)) => {
                let n = long_value(Kind::Number, p.text()).map_err(|e| failed(p, name, e))?;
                origin = Some(Origin::Long(n));
            }
            // ALLOC: one origin a query.
            ("origin", Some(Kind::String)) => origin = Some(Origin::Text(p.text().to_owned())),
            ("origin", Some(Kind::StartObject | Kind::StartArray)) => {
                let (lat, lon) =
                    corner_point(p, Corner::BottomLeft).map_err(|e| failed(p, name, e))?;
                origin = Some(Origin::Point(lat, lon));
            }
            ("boost", Some(Kind::Number | Kind::String)) => {
                boost = float_value(p).map_err(|e| failed(p, name, e))?;
            }
            ("_name", Some(Kind::String)) => name_value(p)?,
            _ => return Err(type_error(p, name, kind)),
        }
    }
    let (Some(field), Some(origin), Some(pivot)) = (field.clone(), origin.clone(), pivot.clone())
    else {
        let missing: Vec<&str> = [
            ("field", field.is_none()),
            ("origin", origin.is_none()),
            ("pivot", pivot.is_none()),
        ]
        .iter()
        .filter(|(_, m)| *m)
        .map(|(n, _)| *n)
        // ALLOC: error path; at most three names.
        .collect();
        return Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!("Required [{}]", missing.join(", ")),
        ));
    };
    let q = DistanceFeature {
        field,
        origin,
        pivot,
    };
    // ALLOC: one box a distance_feature query.
    Ok(More::DistanceFeature(Box::new(q), boost))
}

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `MappedFieldType.typeName()` of a type this query refuses.
pub(super) fn type_name(ty: &FieldType) -> &'static str {
    match ty {
        FieldType::Text => "text",
        FieldType::Keyword => "keyword",
        FieldType::Int { name, .. } => name,
        FieldType::Long => "long",
        FieldType::Float => "float",
        FieldType::Double => "double",
        FieldType::HalfFloat => "half_float",
        FieldType::Scaled(_) => "scaled_float",
        FieldType::Date => "date",
        FieldType::GeoPoint => "geo_point",
        FieldType::Ip => "ip",
        FieldType::Boolean => "boolean",
        FieldType::Wildcard => "wildcard",
        FieldType::Unsupported(_) => "unsupported",
    }
}

/// `doToQuery`: the field type's distance feature query.
pub fn build(cx: &QueryContext<'_>, q: &DistanceFeature) -> Result<Clause, Failure> {
    let Some(f) = cx.field(&q.field)? else {
        return Ok(match_none());
    };
    let (key, query) = match &f.ty {
        FieldType::Date => {
            if !f.indexed && !f.doc_values {
                // ALLOC: error path; one message.
                return Err(illegal(format!(
                    "Cannot search on field [{}] since it is both not indexed, and does not have doc_values enabled.",
                    q.field
                )));
            }
            let text = match &q.origin {
                // ALLOC: one origin's text.
                Origin::Long(n) => n.to_string(),
                Origin::Text(t) => t.clone(),
                // `GeoPoint.toString()`, which no date format reads.
                // ALLOC: one origin's text.
                Origin::Point(lat, lon) => format!(
                    "{}, {}",
                    oss_doc::mapping::json::java_double(*lat),
                    oss_doc::mapping::json::java_double(*lon)
                ),
            };
            let origin = date_math::parse_at(&text, true, cx.now_millis)
                .map_err(|e| e.into_failure(&text))?;
            let pivot = time_value_millis(&q.pivot, "distance_feature.pivot").map_err(illegal)?;
            let query = long_field::new_distance_feature_query(&q.field, 1.0, origin, pivot)
                .map_err(|e| engine_refusal(&e))?;
            // ALLOC: one key a distance_feature query.
            (
                format!("distance_feature({},{origin},{pivot})", q.field),
                query,
            )
        }
        FieldType::GeoPoint => {
            let (lat, lon) = match &q.origin {
                Origin::Point(lat, lon) => (*lat, *lon),
                Origin::Text(t) => {
                    string_corner(t, Corner::BottomLeft).map_err(DslError::into_failure)?
                }
                Origin::Long(_) => {
                    return Err(illegal(
                        "Illegal type [class java.lang.Long] for [origin]! Must be of type [geo_point] or [string] for geo_point fields!"
                            // ALLOC: error path; one message.
                            .to_owned(),
                    ));
                }
            };
            let pivot = parse_distance(&q.pivot, 1.0).map_err(DslError::into_failure)?;
            let query = lat_lon_point::new_distance_feature_query(&q.field, 1.0, lat, lon, pivot)
                .map_err(|e| engine_refusal(&e))?;
            // ALLOC: one key a distance_feature query.
            (
                format!("distance_feature({},{lat:?},{lon:?},{pivot:?})", q.field),
                query,
            )
        }
        FieldType::Unsupported(_) => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!(
                "[distance_feature] on {} [{}]",
                f.ty.refusal_name(),
                q.field
            )));
        }
        other => {
            // ALLOC: error path; one message.
            return Err(illegal(format!(
                "Illegal data type of [{}]![distance_feature] query can only be run on a date, date_nanos or geo_point field type!",
                type_name(other)
            )));
        }
    };
    // ALLOC: one box a distance_feature query.
    Ok(Clause::Extended(Box::new(ExtendedQuery::Document(
        DocumentClause::new(key, Arc::from(query)),
    ))))
}

#[cfg(test)]
#[path = "distance_feature_tests.rs"]
mod tests;
