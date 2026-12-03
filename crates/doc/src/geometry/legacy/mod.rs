//! `ShapeParser.parse` (`org.opensearch.common.geo.parsers`): the older shape
//! parser the `geo_shape` query reads its inline `shape` with, then the
//! `buildGeometry` of the builder it returns. An object is GeoJSON
//! (`GeoJsonParser`), a string WKT (`GeoWKTParser`), `null` no shape.
//!
//! The query reads with the mapper's defaults: `coerce` off, `ignore_z_value`
//! on, and an orientation `buildGeometry` drops. The builders are not ported:
//! [`Shape`] holds what each holds, the checks their constructors make are
//! made where the parsers call them, and [`build`] is their `buildGeometry`,
//! which copies longitudes and latitudes into the `libs/geo` geometry and
//! drops altitudes.
//!
//! Where the Java throws a `NullPointerException`, this refuses with
//! `opensearch_parse_exception`, at the same point (see the spec's Differs).

mod geojson;
mod tokens;
mod wkt;

use super::{Circle, Geometry, Line, Point, Polygon, Rectangle};
use crate::mapping::MappingError;
use crate::mapping::json::Json;

/// How deep a shape may nest: JSON levels, or WKT geometry collections.
const MAX_NESTING: usize = 100;

/// JTS's `Coordinate`: `z` is `NaN` for a point of two dimensions.
#[derive(Clone, Copy, Debug)]
struct Coord {
    x: f64,
    y: f64,
    z: f64,
}

impl Coord {
    fn dims(self) -> usize {
        if self.z.is_nan() { 2 } else { 3 }
    }

    /// `Coordinate.equals`: `equals2D`, `==` on each axis, so `NaN` never
    /// equals and `-0.0` equals `0.0`.
    fn same_2d(self, other: Coord) -> bool {
        self.x == other.x && self.y == other.y
    }
}

/// A ring's points.
type Ring = Vec<Coord>;

/// What a builder holds, before `buildGeometry`. `None` is a member the
/// parser read as `null` (or WKT's `EMPTY`), which `buildGeometry` fails on.
#[derive(Debug)]
enum Shape {
    Point(Coord),
    MultiPoint(Vec<Coord>),
    Line(Vec<Coord>),
    MultiLine(Vec<Option<Vec<Coord>>>),
    Polygon(Ring, Vec<Ring>),
    MultiPolygon(Vec<(Ring, Vec<Ring>)>),
    Envelope(Coord, Coord),
    /// The centre (`None` when the coordinates were not a point) and the
    /// radius in meters.
    Circle(Option<Coord>, f64),
    Collection(Vec<Option<Shape>>),
}

/// `GeoShapeType`, as `forName` names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Type {
    Point,
    MultiPoint,
    LineString,
    MultiLineString,
    Polygon,
    MultiPolygon,
    Envelope,
    Circle,
    GeometryCollection,
}

impl Type {
    /// `GeoShapeType.forName`: any case; `bbox` is `envelope`.
    fn for_name(name: &str) -> Result<Self, MappingError> {
        // ALLOC: one name a shape, bounded by the value's bytes.
        Ok(match name.to_lowercase().as_str() {
            "point" => Type::Point,
            "multipoint" => Type::MultiPoint,
            "linestring" => Type::LineString,
            "multilinestring" => Type::MultiLineString,
            "polygon" => Type::Polygon,
            "multipolygon" => Type::MultiPolygon,
            "envelope" | "bbox" => Type::Envelope,
            "circle" => Type::Circle,
            "geometrycollection" => Type::GeometryCollection,
            // ALLOC: error path; one message.
            _ => {
                return Err(MappingError::illegal_argument(&format!(
                    "unknown geo_shape [{name}]"
                )));
            }
        })
    }

    /// `toString`: the shape's name.
    fn name(self) -> &'static str {
        match self {
            Type::Point => "point",
            Type::MultiPoint => "multipoint",
            Type::LineString => "linestring",
            Type::MultiLineString => "multilinestring",
            Type::Polygon => "polygon",
            Type::MultiPolygon => "multipolygon",
            Type::Envelope => "envelope",
            Type::Circle => "circle",
            Type::GeometryCollection => "geometrycollection",
        }
    }
}

/// `OpenSearchParseException(msg)`.
fn parse_error(msg: &str) -> MappingError {
    MappingError::opensearch_parse(msg)
}

/// The refusal where the Java throws a `NullPointerException` on
/// coordinates of the wrong depth.
fn wrong_depth(ty: Type) -> MappingError {
    // ALLOC: error path; one message.
    parse_error(&format!(
        "invalid coordinates for geo_shape [{}]",
        ty.name()
    ))
}

/// The refusal where the Java's `buildGeometry` meets a `null` member.
fn null_member(ty: Type) -> MappingError {
    // ALLOC: error path; one message.
    parse_error(&format!(
        "geo_shape [{}] cannot have a null or EMPTY member",
        ty.name()
    ))
}

/// The refusal where the Java's `PolygonBuilder` meets an `EMPTY` ring or
/// polygon.
fn empty_member(ty: Type) -> MappingError {
    // ALLOC: error path; one message.
    parse_error(&format!(
        "geo_shape [{}] cannot have an EMPTY member",
        ty.name()
    ))
}

/// `CoordinatesBuilder.coordinate`: every point of a list has the first
/// one's dimensions.
fn add(points: &mut Vec<Coord>, c: Coord) -> Result<(), MappingError> {
    if let Some(first) = points.first()
        && first.dims() != c.dims()
    {
        // ALLOC: error path; one message.
        return Err(MappingError::opensearch(&format!(
            "unable to add coordinate to CoordinateBuilder: coordinate dimensions do not match. Expected [{}] but found [{}]",
            first.dims(),
            c.dims()
        )));
    }
    // ALLOC: one point a coordinate of the shape, bounded by the value's bytes.
    points.push(c);
    Ok(())
}

/// `ShapeBuilder(List<Coordinate>)`: a point list is not empty.
fn not_empty(points: &[Coord]) -> Result<(), MappingError> {
    if points.is_empty() {
        return Err(MappingError::illegal_argument(
            "cannot create point collection with empty set of points",
        ));
    }
    Ok(())
}

/// `new LineStringBuilder(coordinates)`: two points or more.
fn line(points: Vec<Coord>) -> Result<Vec<Coord>, MappingError> {
    not_empty(&points)?;
    if points.len() < 2 {
        // ALLOC: error path; one message.
        return Err(MappingError::illegal_argument(&format!(
            "invalid number of points in LineString (found [{}] - must be >= 2)",
            points.len()
        )));
    }
    Ok(points)
}

/// `ShapeParser.parse` then `buildGeometry`: the query's inline shape, or
/// `None` for `null` and WKT's `EMPTY` point, line, polygon, multipolygon,
/// envelope and collection.
///
/// # Errors
/// The Java's exception type and message for a malformed shape.
pub fn parse(value: &Json) -> Result<Option<Geometry>, MappingError> {
    parse_shape(value)?
        .as_ref()
        .map(LegacyShape::build)
        .transpose()
}

/// What `ShapeParser.parse` returns: a shape not yet built. The query
/// builds it only once the whole query is read, so a refusal at build time
/// follows every refusal of the query's own parse.
#[derive(Debug)]
pub struct LegacyShape(Shape);

impl LegacyShape {
    /// `buildGeometry`.
    ///
    /// # Errors
    /// The refusals of the `libs/geo` constructors, and a `null` member.
    pub fn build(&self) -> Result<Geometry, MappingError> {
        build(&self.0)
    }
}

/// `ShapeParser.parse` alone: the shape, or `None` for `null` and WKT's
/// `EMPTY` point, line, polygon, multipolygon, envelope and collection.
///
/// # Errors
/// The Java's exception type and message for a malformed shape.
pub fn parse_shape(value: &Json) -> Result<Option<LegacyShape>, MappingError> {
    let shape = match value {
        Json::Null => None,
        Json::Obj(_) => Some(geojson::parse(value)?),
        Json::Str(text) => wkt::parse(text)?,
        _ => return Err(not_a_shape()),
    };
    Ok(shape.map(LegacyShape))
}

/// `ShapeParser.parse`'s refusal of a value that is no shape.
fn not_a_shape() -> MappingError {
    parse_error("shape must be an object consisting of type and coordinates")
}

fn point(c: Coord) -> Point {
    Point::new(c.x, c.y, f64::NAN)
}

/// The longitudes and latitudes of `points`.
fn axes(points: &[Coord]) -> (Vec<f64>, Vec<f64>) {
    // ALLOC: two numbers a point of the shape, bounded by the value's bytes.
    points.iter().map(|c| (c.x, c.y)).unzip()
}

/// `PolygonBuilder.toPolygonGeometry`: `LinearRing`s of the shell and holes.
fn polygon(shell: &[Coord], holes: &[Ring]) -> Result<Polygon, MappingError> {
    let ring = |r: &[Coord]| {
        let (x, y) = axes(r);
        Line::ring(x, y, None)
    };
    let shell = ring(shell)?;
    // ALLOC: one ring a hole of the shape.
    let holes = holes
        .iter()
        .map(|h| ring(h))
        .collect::<Result<Vec<_>, _>>()?;
    Polygon::new(shell, holes)
}

/// Each builder's `buildGeometry`.
fn build(shape: &Shape) -> Result<Geometry, MappingError> {
    Ok(match shape {
        Shape::Point(c) => Geometry::Point(point(*c)),
        // ALLOC: an empty list; `MultiPoint.EMPTY`.
        Shape::MultiPoint(points) if points.is_empty() => Geometry::MultiPoint(Vec::new()),
        // ALLOC: one point a coordinate of the shape.
        Shape::MultiPoint(points) => {
            Geometry::multi_point(points.iter().map(|c| point(*c)).collect())?
        }
        Shape::Line(points) => {
            let (x, y) = axes(points);
            Geometry::Line(Line::new(x, y, None)?)
        }
        // ALLOC: an empty list; `MultiLine.EMPTY`.
        Shape::MultiLine(lines) if lines.is_empty() => Geometry::MultiLine(Vec::new()),
        Shape::MultiLine(lines) => {
            // ALLOC: one line a member of the shape.
            let mut out = Vec::with_capacity(lines.len());
            for l in lines {
                let points = l
                    .as_ref()
                    .ok_or_else(|| null_member(Type::MultiLineString))?;
                let (x, y) = axes(points);
                out.push(Line::new(x, y, None)?);
            }
            Geometry::multi_line(out)?
        }
        Shape::Polygon(shell, holes) => Geometry::Polygon(polygon(shell, holes)?),
        // ALLOC: an empty list; `MultiPolygon.EMPTY`.
        Shape::MultiPolygon(polygons) if polygons.is_empty() => Geometry::MultiPolygon(Vec::new()),
        Shape::MultiPolygon(polygons) => Geometry::multi_polygon(
            // ALLOC: one polygon a member of the shape.
            polygons
                .iter()
                .map(|(shell, holes)| polygon(shell, holes))
                .collect::<Result<Vec<_>, _>>()?,
        )?,
        Shape::Envelope(top_left, bottom_right) => Geometry::Rectangle(Rectangle::new(
            top_left.x,
            bottom_right.x,
            top_left.y,
            bottom_right.y,
        )?),
        Shape::Circle(center, radius) => {
            let c = center.ok_or_else(|| wrong_depth(Type::Circle))?;
            Geometry::Circle(Circle::new(c.x, c.y, f64::NAN, *radius)?)
        }
        // ALLOC: an empty list; `GeometryCollection.EMPTY`.
        Shape::Collection(members) if members.is_empty() => Geometry::Collection(Vec::new()),
        Shape::Collection(members) => {
            // ALLOC: one geometry a member of the shape.
            let mut out = Vec::with_capacity(members.len());
            for m in members {
                let member = m
                    .as_ref()
                    .ok_or_else(|| null_member(Type::GeometryCollection))?;
                out.push(build(member)?);
            }
            Geometry::collection_of(out)?
        }
    })
}
