//! `GeoJson.parseCoordinates` and `CoordinateNode`: a GeoJSON `coordinates`
//! array read token by token as Java reads it, and the geometry parts each
//! shape type makes of it.

use super::{Geometry, Line, Point, Polygon, Rectangle};
use crate::mapping::MappingError;
use crate::mapping::json::Json;

/// `parseCoordinate`'s refusal of a token that is not a number.
pub(super) const MUST_BE_NUMBERS: &str = "geo coordinates must be numbers";

/// A token of a `coordinates` array, as `parseCoordinates` pulls it from
/// Jackson.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Tok {
    Start,
    End,
    Null,
    Num(f64),
    /// A string or a boolean.
    Other,
    /// An object's start, end and field names: Jackson's own tokens, which
    /// `parseCoordinates` reads like any other token that is not a number.
    ObjStart,
    ObjEnd,
    Field,
}

/// The tokens of `value`, in order, as Jackson streams them.
fn flatten(value: &Json, out: &mut Vec<Tok>) {
    match value {
        Json::Arr(items) => {
            out.push(Tok::Start);
            for item in items {
                flatten(item, out);
            }
            out.push(Tok::End);
        }
        Json::Obj(members) => {
            out.push(Tok::ObjStart);
            for (_, member) in members {
                out.push(Tok::Field);
                flatten(member, out);
            }
            out.push(Tok::ObjEnd);
        }
        Json::Num(text) => out.push(Tok::Num(json_double(text))),
        Json::Null => out.push(Tok::Null),
        Json::Bool(_) | Json::Str(_) => out.push(Tok::Other),
    }
}

/// Jackson's `getDoubleValue` of a number token: an integer token is read
/// as an integer first, so `-0` is `0.0` where `-0.0` stays negative.
pub(super) fn json_double(text: &str) -> f64 {
    let v = crate::mapping::java_parse_double(text).unwrap_or(f64::NAN);
    let integer = !text.contains(['.', 'e', 'E']);
    if integer && v == 0.0 { 0.0 } else { v }
}

/// A pull cursor over the tokens; past the array it reads what is not a
/// number, as Java would read the object's next field name.
struct Cursor {
    toks: Vec<Tok>,
    at: usize,
}

impl Cursor {
    fn current(&self) -> Tok {
        self.toks.get(self.at).copied().unwrap_or(Tok::Other)
    }

    fn next(&mut self) -> Tok {
        self.at = self.at.saturating_add(1);
        self.current()
    }
}

/// `CoordinateNode`: a point, or a list of nodes.
#[derive(Clone, Debug)]
pub(super) enum Node {
    Point(Point),
    List(Vec<Node>),
}

/// What reading a `coordinates` array comes to: the node, or a failure of
/// the field's parser, which `ObjectParser` wraps, or of its own check after
/// it, which it does not.
pub(super) enum Read {
    Node(Node),
    Failed(MappingError),
    NotEnded(MappingError),
}

/// The field's parser, then `ObjectParser`'s check that it ended on an
/// array's end. `parseCoordinates` can stop at an inner array's end; the
/// tokens after it then reach `ObjectParser` as values of no field, which
/// it skips.
pub(super) fn coordinates(value: &Json) -> Read {
    // ALLOC: one token a coordinate, bracket and object token, bounded by the document's bytes.
    let mut toks = Vec::new();
    flatten(value, &mut toks);
    let mut cursor = Cursor { toks, at: 0 };
    let node = match parse_coordinates(&mut cursor) {
        Ok(node) => node,
        Err(e) => return Read::Failed(e),
    };
    if cursor.current() != Tok::End {
        return Read::NotEnded(MappingError::illegal_state(
            "parser for [coordinates] did not end on END_ARRAY",
        ));
    }
    // A field name or an object's end among the skipped tokens would steer
    // `ObjectParser` itself; no node reaches here that way, and one that did
    // is not read here.
    let mut depth = 0usize;
    for tok in cursor
        .toks
        .get(cursor.at.saturating_add(1)..)
        .unwrap_or_default()
    {
        match tok {
            Tok::Start | Tok::ObjStart => depth = depth.saturating_add(1),
            Tok::End if depth > 0 => depth = depth.saturating_sub(1),
            Tok::ObjEnd if depth > 0 => depth = depth.saturating_sub(1),
            Tok::Field | Tok::ObjEnd if depth == 0 => {
                return Read::NotEnded(MappingError::unsupported(
                    "a [coordinates] array whose reading ends inside an object",
                ));
            }
            _ => {}
        }
    }
    Read::Node(node)
}

/// `parseCoordinates`, on the start of an array.
fn parse_coordinates(p: &mut Cursor) -> Result<Node, MappingError> {
    let mut token = p.next();
    match token {
        Tok::Null => {
            return Err(MappingError::illegal_argument(
                "coordinates cannot contain NULL values)",
            ));
        }
        Tok::Start | Tok::End => {}
        _ => return Ok(Node::Point(parse_coordinate(p)?)),
    }
    // ALLOC: one node a member, bounded by the document's bytes.
    let mut nodes: Vec<Node> = Vec::new();
    while token != Tok::End {
        let node = parse_coordinates(p)?;
        if let Some(first) = nodes.first()
            && first.dimensions()? != node.dimensions()?
        {
            return Err(MappingError::opensearch_parse(
                "Exception parsing coordinates: number of dimensions do not match",
            ));
        }
        nodes.push(node);
        token = p.next();
    }
    Ok(Node::List(nodes))
}

/// `parseCoordinate`: longitude, latitude and an optional altitude.
fn parse_coordinate(p: &mut Cursor) -> Result<Point, MappingError> {
    let must = || MappingError::opensearch_parse(MUST_BE_NUMBERS);
    let Tok::Num(lon) = p.current() else {
        return Err(must());
    };
    let Tok::Num(lat) = p.next() else {
        return Err(must());
    };
    let mut alt = f64::NAN;
    if let Tok::Num(z) = p.next() {
        alt = z;
        p.next();
    }
    if let Tok::Num(_) = p.current() {
        return Err(MappingError::opensearch_parse(
            "geo coordinates greater than 3 dimensions are not supported",
        ));
    }
    Ok(Point::new(lon, lat, alt))
}

impl Node {
    /// `numDimensions`.
    fn dimensions(&self) -> Result<usize, MappingError> {
        match self {
            Node::Point(p) => Ok(if p.has_z() { 3 } else { 2 }),
            Node::List(children) => match children.first() {
                Some(first) => first.dimensions(),
                None => Err(MappingError::opensearch(
                    "attempting to get number of dimensions on an empty coordinate node",
                )),
            },
        }
    }

    /// The children, or Java's refusal of a single point.
    pub(super) fn children(&self) -> Result<&[Node], MappingError> {
        match self {
            Node::List(children) => Ok(children),
            Node::Point(_) => Err(MappingError::opensearch(
                "expected a list of points but got a point",
            )),
        }
    }

    /// `asPoint`.
    pub(super) fn as_point(&self) -> Result<Point, MappingError> {
        match self {
            Node::Point(p) => Ok(*p),
            Node::List(_) => Err(MappingError::opensearch(
                "expected a single points but got a list",
            )),
        }
    }

    /// `asMultiPoint`.
    pub(super) fn as_multi_point(&self) -> Result<Geometry, MappingError> {
        let points = self
            .children()?
            .iter()
            .map(Node::as_point)
            .collect::<Result<Vec<_>, _>>()?;
        Geometry::multi_point(points)
    }

    /// `asLineComponents`: the points in order, or reversed for a ring of
    /// the other orientation, closed when asked and `coerce` is on.
    #[allow(clippy::type_complexity)]
    fn line_components(
        &self,
        orientation: bool,
        coerce: bool,
        close: bool,
    ) -> Result<(Vec<f64>, Vec<f64>, Option<Vec<f64>>), MappingError> {
        let children = self.children()?;
        if children.len() < 2 {
            return Err(MappingError::opensearch(
                "not enough points to build a line",
            ));
        }
        let needs_closing = if close && coerce {
            let first = children.first().map(Node::as_point).transpose()?;
            let last = children.last().map(Node::as_point).transpose()?;
            first != last
        } else {
            false
        };
        let size = children.len().saturating_add(usize::from(needs_closing));
        let three = self.dimensions()? == 3;
        // ALLOC: one coordinate a point, bounded by the document's bytes.
        let (mut lats, mut lons) = (vec![0.0; size], vec![0.0; size]);
        // ALLOC: as `lats`.
        let mut alts = three.then(|| vec![0.0; size]);
        let count = children.len();
        for (n, node) in children.iter().enumerate() {
            let point = node.as_point()?;
            let i = if orientation {
                n
            } else {
                size.saturating_sub(1).saturating_sub(n)
            };
            if let (Some(lat), Some(lon)) = (lats.get_mut(i), lons.get_mut(i)) {
                *lat = point.y;
                *lon = point.x;
            }
            if let Some(alt) = alts.as_mut().and_then(|a| a.get_mut(i)) {
                *alt = point.z;
            }
        }
        if needs_closing {
            let close = |v: &mut Vec<f64>| {
                if let Some(first) = v.first().copied()
                    && let Some(last) = v.get_mut(count)
                {
                    *last = first;
                }
            };
            close(&mut lats);
            close(&mut lons);
            if let Some(a) = alts.as_mut() {
                close(a);
            }
        }
        Ok((lons, lats, alts))
    }

    /// `asLineString`.
    pub(super) fn as_line(&self, coerce: bool) -> Result<Line, MappingError> {
        let (x, y, z) = self.line_components(true, coerce, false)?;
        Line::new(x, y, z)
    }

    /// `asPolygon`: the first ring the shell, the others holes.
    pub(super) fn as_polygon(
        &self,
        orientation: bool,
        coerce: bool,
    ) -> Result<Polygon, MappingError> {
        let mut rings = Vec::new();
        for node in self.children()? {
            let (x, y, z) = node.line_components(orientation, coerce, true)?;
            // ALLOC: one ring a member, bounded by the document's bytes.
            rings.push(Line::ring(x, y, z)?);
        }
        let mut rings = rings.into_iter();
        let Some(shell) = rings.next() else {
            return Err(MappingError::index_out_of_bounds(
                "Index 0 out of bounds for length 0",
            ));
        };
        Polygon::new(shell, rings.collect())
    }

    /// `asRectangle`: the top-left and bottom-right corners.
    pub(super) fn as_rectangle(&self) -> Result<Geometry, MappingError> {
        let Node::List(children) = self else {
            return Err(MappingError::null_pointer(
                "Cannot invoke \"java.util.List.size()\" because \"this.children\" is null",
            ));
        };
        if children.len() != 2 {
            // ALLOC: error path; one message.
            return Err(MappingError::opensearch_parse(&format!(
                "invalid number of points [{}] provided for geo_shape [ENVELOPE] when expecting an array of 2 coordinates",
                children.len()
            )));
        }
        let corner = |n: Option<&Node>, name: &str| match n {
            Some(Node::Point(p)) => Ok(*p),
            // ALLOC: error path; one message.
            _ => Err(MappingError::null_pointer(&format!(
                "Cannot invoke \"org.opensearch.geometry.Point.getX()\" because \"{name}\" is null"
            ))),
        };
        let top_left = corner(children.first(), "uL")?;
        let bottom_right = corner(children.get(1), "lR")?;
        Ok(Geometry::Rectangle(Rectangle::new(
            top_left.x,
            bottom_right.x,
            top_left.y,
            bottom_right.y,
        )?))
    }
}
