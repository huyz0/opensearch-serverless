//! `GeoJsonParser.parse`: a GeoJSON shape read token by token, its fields in
//! any order, then the builder `GeoShapeType.getBuilder` makes of its
//! `CoordinateNode` after `validate` checks it.

use super::super::coordinates::json_double;
use super::super::parse_distance;
use super::tokens::{Stream, Tok};
use super::{Coord, Ring, Shape, Type, add, line, not_a_shape, parse_error, wrong_depth};
use crate::mapping::MappingError;
use crate::mapping::json::Json;

/// `CoordinateNode`: a point, or a list of nodes.
#[derive(Debug)]
enum Node {
    Leaf(Coord),
    List(Vec<Node>),
}

impl Node {
    /// `isEmpty`: a list of no nodes.
    fn is_empty(&self) -> bool {
        matches!(self, Node::List(children) if children.is_empty())
    }

    /// `numDimensions`: a point's, or the first node's.
    fn dims(&self) -> Result<usize, MappingError> {
        match self {
            Node::Leaf(c) => Ok(c.dims()),
            Node::List(children) => children.first().map_or_else(
                || {
                    Err(MappingError::opensearch(
                        "attempting to get number of dimensions on an empty coordinate node",
                    ))
                },
                Node::dims,
            ),
        }
    }
}

/// The shape object `value`.
pub(super) fn parse(value: &Json) -> Result<Shape, MappingError> {
    let mut stream = Stream::new(value)?;
    object(&mut stream)
}

/// What the fields of a shape object set.
#[derive(Default)]
struct Fields {
    ty: Option<Type>,
    radius: Option<f64>,
    node: Option<Node>,
    geometries: Option<Vec<Option<Shape>>>,
    malformed: Option<String>,
}

/// `GeoJsonParser.parse`, on an object's start: the fields read through a
/// sub-parser, which skips the rest of the object when it closes, then the
/// checks and the builder.
fn object(s: &mut Stream<'_>) -> Result<Shape, MappingError> {
    s.open();
    let read = fields(s);
    s.close();
    let f = read?;
    if let Some(m) = f.malformed {
        return Err(parse_error(&m));
    }
    let Some(ty) = f.ty else {
        return Err(parse_error("shape type not included"));
    };
    if ty == Type::GeometryCollection {
        return f
            .geometries
            .map(Shape::Collection)
            .ok_or_else(|| parse_error("geometries not included"));
    }
    let Some(node) = f.node else {
        return Err(parse_error("coordinates not included"));
    };
    // `radius` sets the type to `circle` or marks the shape malformed, so
    // the Java's check of a radius on another type never fires.
    builder(ty, node, f.radius)
}

/// `malformedException` for a field the type does not take.
fn cannot_have(field: &str, ty: Type) -> String {
    // ALLOC: error path; one message.
    format!("cannot have [{field}] with type set to [{}]", ty.name())
}

/// The loop over the object's tokens up to its end.
fn fields(s: &mut Stream<'_>) -> Result<Fields, MappingError> {
    let mut f = Fields::default();
    loop {
        let name = match s.next() {
            Some(Tok::EndObject) | None => return Ok(f),
            Some(Tok::Field(name)) => name,
            Some(_) => continue,
        };
        match name {
            "type" => {
                s.next();
                let ty = Type::for_name(s.text()?)?;
                match f.ty {
                    Some(prev) if prev != ty => {
                        // ALLOC: error path; one message.
                        f.malformed = Some(format!(
                            "type already parsed as [{}] cannot redefine as [{}]",
                            prev.name(),
                            ty.name()
                        ));
                    }
                    _ => f.ty = Some(ty),
                }
            }
            "coordinates" => {
                s.next();
                let node = coordinates(s)?;
                if let Some(prev) = &f.node
                    && node.dims()? != prev.dims()?
                {
                    return Err(parse_error(
                        "Exception parsing coordinates: number of dimensions do not match",
                    ));
                }
                f.node = Some(node);
            }
            "geometries" => {
                match f.ty {
                    None => f.ty = Some(Type::GeometryCollection),
                    Some(Type::GeometryCollection) => {}
                    Some(ty) => f.malformed = Some(cannot_have("geometries", ty)),
                }
                s.next();
                f.geometries = Some(geometries(s)?);
            }
            "radius" => {
                match f.ty {
                    None => f.ty = Some(Type::Circle),
                    Some(Type::Circle) => {}
                    Some(ty) => f.malformed = Some(cannot_have("radius", ty)),
                }
                s.next();
                f.radius = Some(parse_distance(s.text()?)?);
            }
            "orientation" => {
                if let Some(ty) = f.ty
                    && !matches!(ty, Type::Polygon | Type::MultiPolygon)
                {
                    f.malformed = Some(cannot_have("orientation", ty));
                }
                s.next();
                orientation(s.text()?)?;
            }
            _ => {
                s.next();
                s.skip_children();
            }
        }
    }
}

/// `Orientation.fromString`; the orientation itself is dropped.
fn orientation(text: &str) -> Result<(), MappingError> {
    // ALLOC: one orientation a shape, bounded by the value's bytes.
    let lower = text.to_lowercase();
    match lower.as_str() {
        "right" | "counterclockwise" | "ccw" | "left" | "clockwise" | "cw" => Ok(()),
        // ALLOC: error path; one message.
        _ => Err(MappingError::illegal_argument(&format!(
            "Unknown orientation [{lower}]"
        ))),
    }
}

/// `parseGeometries`: an array of shapes, each an object, a WKT string or
/// `null`.
fn geometries(s: &mut Stream<'_>) -> Result<Vec<Option<Shape>>, MappingError> {
    if s.current() != Some(Tok::StartArray) {
        return Err(parse_error(
            "geometries must be an array of geojson objects",
        ));
    }
    // ALLOC: one shape a member, bounded by the value's bytes.
    let mut out = Vec::new();
    let mut token = s.next();
    while token != Some(Tok::EndArray) {
        let shape = match s.current() {
            Some(Tok::Null) => None,
            Some(Tok::StartObject) => Some(object(s)?),
            Some(Tok::Str(text)) => super::wkt::parse(text)?,
            _ => return Err(not_a_shape()),
        };
        out.push(shape);
        token = s.next();
    }
    Ok(out)
}

/// `parseCoordinates`, on the token after the field's name.
fn coordinates(s: &mut Stream<'_>) -> Result<Node, MappingError> {
    if s.current() == Some(Tok::StartObject) {
        return Err(parse_error("coordinates cannot be specified as objects"));
    }
    let mut token = s.next();
    match token {
        Some(Tok::StartArray | Tok::EndArray) => {}
        Some(Tok::Null) => {
            return Err(MappingError::illegal_argument(
                "coordinates cannot contain NULL values)",
            ));
        }
        _ => return Ok(Node::Leaf(coordinate(s)?)),
    }
    // ALLOC: one node a member, bounded by the value's bytes.
    let mut nodes: Vec<Node> = Vec::new();
    while token != Some(Tok::EndArray) {
        let node = coordinates(s)?;
        if let Some(first) = nodes.first()
            && first.dims()? != node.dims()?
        {
            return Err(parse_error(
                "Exception parsing coordinates: number of dimensions do not match",
            ));
        }
        nodes.push(node);
        token = s.next();
    }
    Ok(Node::List(nodes))
}

/// `parseCoordinate`: longitude, latitude and an optional altitude, which
/// `ignore_z_value` lets through.
fn coordinate(s: &mut Stream<'_>) -> Result<Coord, MappingError> {
    let must = || parse_error("geo coordinates must be numbers");
    let Some(Tok::Num(lon)) = s.current() else {
        return Err(must());
    };
    let Some(Tok::Num(lat)) = s.next() else {
        return Err(must());
    };
    let mut z = f64::NAN;
    if let Some(Tok::Num(alt)) = s.next() {
        z = json_double(alt);
        s.next();
    }
    if let Some(Tok::Num(_)) = s.current() {
        return Err(parse_error(
            "geo coordinates greater than 3 dimensions are not supported",
        ));
    }
    Ok(Coord {
        x: json_double(lon),
        y: json_double(lat),
        z,
    })
}

/// A list node's children; the Java's `NullPointerException` for a point.
fn children(node: &Node, ty: Type) -> Result<&[Node], MappingError> {
    match node {
        Node::List(children) => Ok(children),
        Node::Leaf(_) => Err(wrong_depth(ty)),
    }
}

/// A node's point; the Java's `NullPointerException` for a list.
fn leaf(node: &Node, ty: Type) -> Result<Coord, MappingError> {
    match node {
        Node::Leaf(c) => Ok(*c),
        Node::List(_) => Err(wrong_depth(ty)),
    }
}

/// `GeoShapeType.getBuilder`, each type's `validate` first.
fn builder(ty: Type, node: Node, radius: Option<f64>) -> Result<Shape, MappingError> {
    Ok(match ty {
        Type::Point => Shape::Point(single(&node)?),
        Type::MultiPoint => {
            let points = match &node {
                Node::List(children) if !children.is_empty() => children,
                Node::Leaf(_) => {
                    return Err(parse_error(
                        "single coordinate found when expecting an array of coordinates. change type to point or change data to an array of >0 coordinates",
                    ));
                }
                Node::List(_) => {
                    return Err(parse_error(
                        "no data provided for multipoint object when expecting >0 points (e.g., [[lat, lng]] or [[lat, lng], ...])",
                    ));
                }
            };
            // ALLOC: one point a coordinate of the shape.
            let mut out = Vec::with_capacity(points.len());
            // `validate` checks every member before any is added; adding
            // cannot fail, as `parseCoordinates` refuses siblings of other
            // dimensions, and the list is not empty.
            for p in points {
                out.push(single(p)?);
            }
            Shape::MultiPoint(out)
        }
        Type::LineString => Shape::Line(line_string(&node, ty)?),
        Type::MultiLineString => {
            let lines = children(&node, ty)?;
            if lines.is_empty() {
                return Err(parse_error(
                    "invalid number of lines in MultiLineString (found [0] - must be >= 1)",
                ));
            }
            // ALLOC: one line a member of the shape.
            let mut out = Vec::with_capacity(lines.len());
            for l in lines {
                out.push(Some(line_string(l, ty)?));
            }
            Shape::MultiLine(out)
        }
        Type::Polygon => {
            let (shell, holes) = polygon(&node, ty)?;
            Shape::Polygon(shell, holes)
        }
        Type::MultiPolygon => {
            let polygons = children(&node, ty)?;
            // ALLOC: one polygon a member of the shape.
            let mut out = Vec::with_capacity(polygons.len());
            for p in polygons {
                out.push(polygon(p, ty)?);
            }
            Shape::MultiPolygon(out)
        }
        Type::Envelope => {
            let corners = children(&node, ty)?;
            let [top_left, bottom_right] = corners else {
                // ALLOC: error path; one message.
                return Err(parse_error(&format!(
                    "invalid number of points [{}] provided for geo_shape [envelope] when expecting an array of 2 coordinates",
                    corners.len()
                )));
            };
            // Both corners are points of the same dimensions: `parseCoordinates`
            // refuses siblings that differ, so the builder's check never fires.
            Shape::Envelope(leaf(top_left, ty)?, leaf(bottom_right, ty)?)
        }
        Type::Circle => {
            let radius =
                radius.ok_or_else(|| parse_error("field [radius] is required for [circle]"))?;
            let center = match node {
                Node::Leaf(c) => Some(c),
                Node::List(_) => None,
            };
            Shape::Circle(center, radius)
        }
        // A collection is built from its `geometries` before this is reached.
        Type::GeometryCollection => Shape::Collection(Vec::new()),
    })
}

/// `POINT.validate`.
fn single(node: &Node) -> Result<Coord, MappingError> {
    if node.is_empty() {
        return Err(parse_error(
            "invalid number of points (0) provided when expecting a single coordinate ([lat, lng])",
        ));
    }
    match node {
        Node::Leaf(c) => Ok(*c),
        Node::List(_) => Err(parse_error(
            "multipoint data provided when single point data expected.",
        )),
    }
}

/// `LINESTRING.getBuilder`: two points or more; `ty` names the shape the
/// line belongs to in a refusal of the wrong depth.
fn line_string(node: &Node, ty: Type) -> Result<Vec<Coord>, MappingError> {
    let points = children(node, ty)?;
    if points.len() < 2 {
        // ALLOC: error path; one message.
        return Err(parse_error(&format!(
            "invalid number of points in LineString (found [{}] - must be >= 2)",
            points.len()
        )));
    }
    // ALLOC: one point a coordinate of the shape.
    let mut out = Vec::with_capacity(points.len());
    for p in points {
        add(&mut out, leaf(p, ty)?)?;
    }
    line(out)
}

/// `POLYGON.validate` then `getBuilder`: every ring checked, then the shell
/// and holes built. `PolygonBuilder` checks each ring again, and passes
/// every ring `validate` passed.
fn polygon(node: &Node, ty: Type) -> Result<(Ring, Vec<Ring>), MappingError> {
    let rings = match node {
        Node::List(rings) if !rings.is_empty() => rings,
        _ => {
            return Err(parse_error(
                "invalid LinearRing provided for type polygon. Linear ring must be an array of coordinates",
            ));
        }
    };
    for ring in rings {
        linear_ring(ring, ty)?;
    }
    let mut built = rings.iter().map(|r| line_string(r, ty));
    let shell = built.next().transpose()?.unwrap_or_default();
    // ALLOC: one ring a hole of the shape.
    let holes = built.collect::<Result<Vec<_>, _>>()?;
    Ok((shell, holes))
}

/// `POLYGON.validateLinearRing` with `coerce` off: four points or more, the
/// first and last the same.
fn linear_ring(node: &Node, ty: Type) -> Result<(), MappingError> {
    let points = match node {
        Node::List(points) if !points.is_empty() => points,
        Node::List(_) => {
            return Err(parse_error(
                "Invalid LinearRing found. No coordinate array provided",
            ));
        }
        Node::Leaf(_) => {
            return Err(parse_error(
                "Invalid LinearRing found. Found a single coordinate when expecting a coordinate array",
            ));
        }
    };
    if points.len() < 4 {
        // ALLOC: error path; one message.
        return Err(parse_error(&format!(
            "invalid number of points in LinearRing (found [{}] - must be >= [4])",
            points.len()
        )));
    }
    let first = points.first().map(|p| leaf(p, ty)).transpose()?;
    let last = points.last().and_then(|p| match p {
        Node::Leaf(c) => Some(*c),
        Node::List(_) => None,
    });
    let closed = matches!((first, last), (Some(a), Some(b)) if a.same_2d(b));
    if !closed {
        return Err(parse_error(
            "invalid LinearRing found (coordinates are not closed)",
        ));
    }
    Ok(())
}
