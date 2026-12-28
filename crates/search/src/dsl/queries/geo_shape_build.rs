//! The `geo_shape` query's Lucene query: `AbstractGeometryQueryBuilder.doToQuery`
//! and `GeoShapeQueryBuilder.buildShapeQuery`, then `VectorGeoShapeQueryProcessor`
//! over a `geo_shape` field and `VectorGeoPointShapeQueryProcessor` over a
//! `geo_point` field (server/src/main/java/org/opensearch/index/query/) at
//! OpenSearch 3.10.0. The query scores as a constant.

use std::sync::Arc;

use lucene_search::document::DocumentQuery;
use lucene_search::document::geo::{QueryRelation, lat_lon_point, lat_lon_shape};
use lucene_search::extended_query::{DocumentClause, ExtendedQuery};
use lucene_search::{BooleanQuery, Clause, ConstantScoreQuery};
use lucene_util::geo::{
    Circle as LuceneCircle, GeoEncodingUtils, LatLonGeometry, Line as LuceneLine,
    Point as LucenePoint, Rectangle as LuceneRectangle,
};
use oss_doc::geometry::{Geometry, query_lines, query_polygons};
use oss_doc::mapping::MappingError;

use super::geo_distance::{engine_refusal, shard_failure};
use super::geo_shape::{GeoShape, Relation, shape_failure};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, match_none};
use crate::mapping::FieldType;

/// How the reader's mapping names a `geo_shape` field.
const GEO_SHAPE: &str = "a [geo_shape] field";

/// Whether the reader's mapping holds `ty` as a `geo_shape` field.
pub(super) fn is_geo_shape(ty: &FieldType) -> bool {
    matches!(ty, FieldType::Unsupported(what) if what == GEO_SHAPE)
}

/// `VectorGeoShapeQueryProcessor` of one Lucene geometry under
/// `intersects`, as `geo_bounding_box` and `geo_distance` call it on a
/// `geo_shape` field; `key` names the query for the cache.
pub(super) fn shape_intersects(
    field: &str,
    geometry: LatLonGeometry,
    key: String,
) -> Result<Clause, Failure> {
    let query = lat_lon_shape::new_geometry_query(field, QueryRelation::Intersects, &[geometry])
        .map_err(|e| engine_refusal(&e))?;
    Ok(document(key, query))
}

/// A Lucene refusal of a geometry, as the `IllegalArgumentException` it is.
fn lucene(e: impl std::fmt::Display) -> Failure {
    // ALLOC: error path; one message.
    Failure::plain("illegal_argument_exception", e.to_string())
}

fn refusal(e: &MappingError) -> Failure {
    shape_failure(e)
}

/// The type name `fieldType.typeName()` gives a field this reader maps.
fn type_name(ty: &FieldType) -> &str {
    match ty {
        // "a [t] field", or "a [t] field with [option]".
        FieldType::Unsupported(what) => what
            .strip_prefix("a [")
            .and_then(|rest| rest.split(']').next())
            .unwrap_or(what),
        other => super::build::type_name(other),
    }
}

/// `doToQuery`, then `buildShapeQuery`.
pub fn build(cx: &QueryContext<'_>, q: &GeoShape) -> Result<Clause, Failure> {
    // `fieldMapper` is read before `ignore_unmapped`, as in Java.
    let Some(field) = cx.field(&q.field)? else {
        if q.ignore_unmapped {
            return Ok(match_none());
        }
        // A metadata field is a field, of its own type.
        if q.field.starts_with('_') {
            return Err(unsupported_type(&q.field, &q.field));
        }
        // ALLOC: error path; one message.
        return Err(shard_failure(format!(
            "failed to find type for field [{}]",
            q.field
        )));
    };
    let inner = match &field.ty {
        ty if is_geo_shape(ty) => shape_query(q)?,
        FieldType::GeoPoint => point_query(q)?,
        other => return Err(unsupported_type(&q.field, type_name(other))),
    };
    if matches!(inner, Clause::MatchNoDocs(_)) {
        return Ok(inner);
    }
    // ALLOC: one box a geo_shape query.
    Ok(Clause::ConstantScore(Box::new(ConstantScoreQuery::new(
        inner, 1.0,
    ))))
}

fn unsupported_type(field: &str, ty: &str) -> Failure {
    // ALLOC: error path; one message.
    shard_failure(format!(
        "Field [{field}] is of unsupported type [{ty}] for [geo_shape] query"
    ))
}

fn document(key: String, query: Box<dyn DocumentQuery>) -> Clause {
    // ALLOC: one boxed clause a geometry query.
    Clause::Extended(Box::new(ExtendedQuery::Document(DocumentClause::new(
        key,
        Arc::from(query),
    ))))
}

fn lucene_relation(r: Relation) -> QueryRelation {
    match r {
        Relation::Intersects => QueryRelation::Intersects,
        Relation::Disjoint => QueryRelation::Disjoint,
        Relation::Within => QueryRelation::Within,
        Relation::Contains => QueryRelation::Contains,
    }
}

/// `VectorGeoShapeQueryProcessor`: the shape's Lucene geometries, matched
/// by `LatLonShape.newGeometryQuery`; none matches nothing.
fn shape_query(q: &GeoShape) -> Result<Clause, Failure> {
    // ALLOC: one geometry a member of the query's shape, bounded by the body's recording.
    let mut geometries = Vec::new();
    collect(&q.shape, &mut geometries)?;
    if geometries.is_empty() {
        return Ok(match_none());
    }
    let query =
        lat_lon_shape::new_geometry_query(&q.field, lucene_relation(q.relation), &geometries)
            .map_err(|e| engine_refusal(&e))?;
    // ALLOC: one key a geo query, the shape wide.
    let key = format!("geo_shape({},{:?},{:?})", q.field, q.relation, q.shape);
    Ok(document(key, query))
}

/// `LuceneGeometryCollector`: each member visited in order.
fn collect(g: &Geometry, out: &mut Vec<LatLonGeometry>) -> Result<(), Failure> {
    match g {
        Geometry::Circle(c) => {
            if !c.empty {
                let circle = LuceneCircle::new(c.y, c.x, c.radius_meters).map_err(lucene)?;
                out.push(LatLonGeometry::Circle(circle));
            }
        }
        Geometry::Collection(members) => {
            for m in members {
                collect(m, out)?;
            }
        }
        Geometry::Line(line) => {
            if !line.is_empty() {
                lines(std::slice::from_ref(line), out)?;
            }
        }
        Geometry::MultiLine(multi) => lines(multi, out)?,
        Geometry::MultiPoint(points) => {
            for p in points {
                collect(&Geometry::Point(*p), out)?;
            }
        }
        Geometry::MultiPolygon(multi) => {
            if !multi.is_empty() {
                polygons(multi, out)?;
            }
        }
        Geometry::Point(p) => {
            if !p.empty {
                // Quantized, as the tessellator leaves a point unquantized.
                let lat = GeoEncodingUtils::decode_latitude(
                    GeoEncodingUtils::encode_latitude(p.y).map_err(lucene)?,
                );
                let lon = GeoEncodingUtils::decode_longitude(
                    GeoEncodingUtils::encode_longitude(p.x).map_err(lucene)?,
                );
                out.push(LatLonGeometry::Point(
                    LucenePoint::new(lat, lon).map_err(lucene)?,
                ));
            }
        }
        Geometry::Polygon(polygon) => {
            if !polygon.is_empty() {
                polygons(std::slice::from_ref(polygon), out)?;
            }
        }
        Geometry::Rectangle(r) => {
            if !r.empty {
                let rect =
                    LuceneRectangle::new(r.min_y, r.max_y, r.min_x, r.max_x).map_err(lucene)?;
                out.push(LatLonGeometry::Rectangle(rect));
            }
        }
    }
    Ok(())
}

fn lines(input: &[oss_doc::geometry::Line], out: &mut Vec<LatLonGeometry>) -> Result<(), Failure> {
    // ALLOC: one line a piece of the query's lines.
    let pieces: Vec<LuceneLine> = query_lines(input).map_err(|e| refusal(&e))?;
    // ALLOC: one geometry a piece of the query's lines.
    out.extend(pieces.into_iter().map(LatLonGeometry::Line));
    Ok(())
}

fn polygons(
    input: &[oss_doc::geometry::Polygon],
    out: &mut Vec<LatLonGeometry>,
) -> Result<(), Failure> {
    let pieces = query_polygons(input).map_err(|e| refusal(&e))?;
    // ALLOC: one geometry a piece of the query's polygons.
    out.extend(pieces.into_iter().map(LatLonGeometry::Polygon));
    Ok(())
}

/// `VectorGeoPointShapeQueryProcessor`: only `intersects`, and only shapes
/// with an area.
fn point_query(q: &GeoShape) -> Result<Clause, Failure> {
    if q.relation != Relation::Intersects {
        // ALLOC: error path; one message.
        return Err(shard_failure(format!(
            "{} query relation not supported for Field [{}].",
            q.relation.constant(),
            q.field
        )));
    }
    point_shape(&q.field, &q.shape)
}

/// `ShapeVisitor`: one query a geometry, a collection's members all
/// required.
fn point_shape(field: &str, g: &Geometry) -> Result<Clause, Failure> {
    // `GeoShapeType.toString()` is its lower-case name.
    let refused = |ty: &str| {
        // ALLOC: error path; one message.
        shard_failure(format!("Field [{field}] does not support {ty} queries"))
    };
    let query = match g {
        Geometry::Circle(c) => lat_lon_point::new_distance_query(field, c.y, c.x, c.radius_meters),
        Geometry::Collection(members) => {
            if members.is_empty() {
                return Ok(match_none());
            }
            // ALLOC: one query a member of the query's collection, bounded by the body's recording.
            let filter = members
                .iter()
                .map(|m| point_shape(field, m))
                .collect::<Result<Vec<_>, _>>()?;
            // ALLOC: one box a collection of the query's shape.
            return Ok(Clause::Boolean(Box::new(BooleanQuery {
                filter,
                ..BooleanQuery::default()
            })));
        }
        Geometry::Line(_) => return Err(refused("linestring")),
        Geometry::MultiLine(_) => return Err(refused("multilinestring")),
        Geometry::MultiPoint(_) => return Err(refused("multipoint")),
        Geometry::Point(_) => return Err(refused("point")),
        Geometry::Polygon(p) => {
            let pieces = query_polygons(std::slice::from_ref(p)).map_err(|e| refusal(&e))?;
            lat_lon_point::new_polygon_query(field, &pieces)
        }
        Geometry::MultiPolygon(multi) => {
            let pieces = query_polygons(multi).map_err(|e| refusal(&e))?;
            lat_lon_point::new_polygon_query(field, &pieces)
        }
        Geometry::Rectangle(r) => {
            lat_lon_point::new_box_query(field, r.min_y, r.max_y, r.min_x, r.max_x)
        }
    }
    .map_err(|e| engine_refusal(&e))?;
    // ALLOC: one key a geo query, the shape wide.
    let key = format!("geo_shape_point({field},{g:?})");
    Ok(document(key, query))
}
