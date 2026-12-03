//! Geometries as OpenSearch's `org.opensearch.geometry` (libs/geo) holds
//! them, and the parsers that read them: GeoJSON (`GeoJson`) and WKT
//! (`WellKnownText`), chosen as `GeometryParser.geometryFormat` chooses,
//! then checked by `StandardValidator`.
//!
//! Ported at OpenSearch 3.10.0. Each constructor makes the checks Java's
//! makes, with its message; a geometry that exists here is one Java could
//! build.

mod coordinates;
mod geojson;
mod legacy;
mod line_split;
mod normalize;
mod polygon_split;
mod prepare;
mod validate;
mod wkt;

pub use legacy::parse as parse_legacy;
pub use prepare::prepare;

use crate::mapping::MappingError;
use crate::mapping::json::{Json, java_double};

/// `GeometryCollection`'s check that a collection is not empty.
const EMPTY_COLLECTION: &str = "the list of shapes cannot be null or empty";

/// `Double.compare(a, b) == 0`: `NaN` equals `NaN`, and `0.0` is not `-0.0`.
fn same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a.is_nan() && b.is_nan())
}

/// A `Point`: `x` the longitude, `y` the latitude, `z` `NaN` when none.
#[derive(Clone, Copy, Debug)]
pub struct Point {
    /// The longitude.
    pub x: f64,
    /// The latitude.
    pub y: f64,
    /// The altitude, `NaN` when there is none.
    pub z: f64,
    /// `Point.EMPTY`, which WKT's `POINT EMPTY` reads.
    pub empty: bool,
}

impl Point {
    /// `Point.EMPTY`.
    pub const EMPTY: Point = Point {
        x: f64::NAN,
        y: f64::NAN,
        z: f64::NAN,
        empty: true,
    };

    /// `new Point(x, y, z)`; `z` `NaN` for none.
    #[must_use]
    pub fn new(x: f64, y: f64, z: f64) -> Self {
        Self {
            x,
            y,
            z,
            empty: false,
        }
    }

    /// `hasZ`.
    #[must_use]
    pub fn has_z(&self) -> bool {
        !self.z.is_nan()
    }
}

impl PartialEq for Point {
    /// `Point.equals`.
    fn eq(&self, o: &Self) -> bool {
        self.empty == o.empty && same(self.y, o.y) && same(self.x, o.x) && same(self.z, o.z)
    }
}

/// A `Line`, or the points of a `LinearRing`.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// The longitudes.
    pub x: Vec<f64>,
    /// The latitudes.
    pub y: Vec<f64>,
    /// The altitudes, when the line has them.
    pub z: Option<Vec<f64>>,
}

impl Line {
    /// `Line.EMPTY`.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            x: Vec::new(),
            y: Vec::new(),
            z: None,
        }
    }

    /// `new Line(x, y, z)`.
    ///
    /// # Errors
    /// Java's `IllegalArgumentException`s for unequal lengths or fewer than
    /// two points.
    pub fn new(x: Vec<f64>, y: Vec<f64>, z: Option<Vec<f64>>) -> Result<Self, MappingError> {
        if y.len() != x.len() {
            return Err(MappingError::illegal_argument(
                "x and y must be equal length",
            ));
        }
        if y.len() < 2 {
            return Err(MappingError::illegal_argument(
                "at least two points in the line is required",
            ));
        }
        if z.as_ref().is_some_and(|z| z.len() != x.len()) {
            return Err(MappingError::illegal_argument(
                "z and x must be equal length",
            ));
        }
        Ok(Self { x, y, z })
    }

    /// `new LinearRing(x, y, z)`: a line that closes on itself.
    ///
    /// # Errors
    /// As [`Line::new`], and Java's message for a ring whose first and last
    /// points differ.
    pub fn ring(x: Vec<f64>, y: Vec<f64>, z: Option<Vec<f64>>) -> Result<Self, MappingError> {
        let line = Self::new(x, y, z)?;
        let last = line.x.len().saturating_sub(1);
        let differ = |v: &[f64]| v.first() != v.get(last);
        if differ(&line.x) || differ(&line.y) || line.z.as_deref().is_some_and(differ) {
            let at = |v: &[f64], i: usize| java_double(v.get(i).copied().unwrap_or(f64::NAN));
            let z = line.z.as_deref().map_or_else(String::new, |z| {
                format!(" z[0]={} z[{last}]={}", at(z, 0), at(z, last))
            });
            // ALLOC: error path; one message.
            return Err(MappingError::illegal_argument(&format!(
                "first and last points of the linear ring must be the same (it must close itself): x[0]={} x[{last}]={} y[0]={} y[{last}]={}{z}",
                at(&line.x, 0),
                at(&line.x, last),
                at(&line.y, 0),
                at(&line.y, last),
            )));
        }
        Ok(line)
    }

    /// The number of points.
    #[must_use]
    pub fn len(&self) -> usize {
        self.x.len()
    }

    /// `isEmpty`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.y.is_empty()
    }

    /// `hasZ`.
    #[must_use]
    pub fn has_z(&self) -> bool {
        self.z.is_some()
    }

    /// The altitude of point `i`, `NaN` when the line has none.
    #[must_use]
    pub fn z_at(&self, i: usize) -> f64 {
        self.z
            .as_ref()
            .and_then(|z| z.get(i).copied())
            .unwrap_or(f64::NAN)
    }
}

/// A `Polygon`: a shell and its holes, each a closed ring.
#[derive(Clone, Debug, PartialEq)]
pub struct Polygon {
    /// The outer ring.
    pub shell: Line,
    /// The holes.
    pub holes: Vec<Line>,
}

impl Polygon {
    /// `Polygon.EMPTY`.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            shell: Line::empty(),
            holes: Vec::new(),
        }
    }

    /// `new Polygon(shell, holes)`.
    ///
    /// # Errors
    /// Java's messages for a ring of fewer than four points and a hole of
    /// other dimensions than the shell.
    pub fn new(shell: Line, holes: Vec<Line>) -> Result<Self, MappingError> {
        let check = |ring: &Line| {
            if ring.len() < 4 {
                Err(MappingError::illegal_argument(
                    "at least 4 polygon points required",
                ))
            } else {
                Ok(())
            }
        };
        check(&shell)?;
        for hole in &holes {
            if hole.has_z() != shell.has_z() {
                return Err(MappingError::illegal_argument(
                    "holes must have the same number of dimensions as the polygon",
                ));
            }
            check(hole)?;
        }
        Ok(Self { shell, holes })
    }

    /// `isEmpty`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shell.is_empty()
    }
}

/// A `Rectangle`: an envelope (`ENVELOPE`, WKT's `BBOX`).
#[derive(Clone, Copy, Debug)]
pub struct Rectangle {
    /// The western longitude.
    pub min_x: f64,
    /// The eastern longitude.
    pub max_x: f64,
    /// The northern latitude.
    pub max_y: f64,
    /// The southern latitude.
    pub min_y: f64,
    /// The lower altitude, `NaN` when none.
    pub min_z: f64,
    /// The upper altitude, `NaN` when none.
    pub max_z: f64,
    /// `Rectangle.EMPTY`.
    pub empty: bool,
}

impl Rectangle {
    /// `Rectangle.EMPTY`.
    pub const EMPTY: Rectangle = Rectangle {
        min_x: f64::NAN,
        max_x: f64::NAN,
        max_y: f64::NAN,
        min_y: f64::NAN,
        min_z: f64::NAN,
        max_z: f64::NAN,
        empty: true,
    };

    /// `new Rectangle(minX, maxX, maxY, minY)`.
    ///
    /// # Errors
    /// Java's message (sic) for a top below the bottom.
    pub fn new(min_x: f64, max_x: f64, max_y: f64, min_y: f64) -> Result<Self, MappingError> {
        if max_y < min_y {
            return Err(MappingError::illegal_argument(
                "max y cannot be less than min x",
            ));
        }
        Ok(Self {
            min_x,
            max_x,
            max_y,
            min_y,
            min_z: f64::NAN,
            max_z: f64::NAN,
            empty: false,
        })
    }
}

/// A `Circle`, which the GeoJSON and WKT parsers read and `geo_shape`
/// refuses to index.
#[derive(Clone, Copy, Debug)]
pub struct Circle {
    /// The centre's longitude.
    pub x: f64,
    /// The centre's latitude.
    pub y: f64,
    /// The centre's altitude, `NaN` when none.
    pub z: f64,
    /// The radius in meters.
    pub radius_meters: f64,
    /// `Circle.EMPTY`.
    pub empty: bool,
}

impl Circle {
    /// `new Circle(x, y, z, radiusMeters)`.
    ///
    /// # Errors
    /// Java's message for a negative radius.
    pub fn new(x: f64, y: f64, z: f64, radius_meters: f64) -> Result<Self, MappingError> {
        if radius_meters < 0.0 {
            // ALLOC: error path; one message.
            return Err(MappingError::illegal_argument(&format!(
                "Circle radius [{}] cannot be negative",
                java_double(radius_meters)
            )));
        }
        Ok(Self {
            x,
            y,
            z,
            radius_meters,
            empty: false,
        })
    }
}

/// Any geometry Java's `Geometry` can be.
#[derive(Clone, Debug)]
pub enum Geometry {
    /// `Point`.
    Point(Point),
    /// `MultiPoint`; empty only from WKT's `MULTIPOINT EMPTY`.
    MultiPoint(Vec<Point>),
    /// `Line` (GeoJSON's `LineString`).
    Line(Line),
    /// `MultiLine`.
    MultiLine(Vec<Line>),
    /// `Polygon`.
    Polygon(Polygon),
    /// `MultiPolygon`.
    MultiPolygon(Vec<Polygon>),
    /// `GeometryCollection`.
    Collection(Vec<Geometry>),
    /// `Rectangle`.
    Rectangle(Rectangle),
    /// `Circle`.
    Circle(Circle),
}

impl Geometry {
    /// `hasZ`.
    #[must_use]
    pub fn has_z(&self) -> bool {
        match self {
            Geometry::Point(p) => p.has_z(),
            Geometry::Line(l) => l.has_z(),
            Geometry::Polygon(p) => p.shell.has_z(),
            Geometry::Rectangle(r) => !r.max_z.is_nan(),
            Geometry::Circle(c) => !c.z.is_nan(),
            Geometry::MultiPoint(v) => v.first().is_some_and(Point::has_z),
            Geometry::MultiLine(v) => v.first().is_some_and(Line::has_z),
            Geometry::MultiPolygon(v) => v.first().is_some_and(|p| p.shell.has_z()),
            Geometry::Collection(v) => v.first().is_some_and(Geometry::has_z),
        }
    }

    /// `new GeometryCollection<>(shapes)` and the multi-geometries built on
    /// it: not empty, and every member of the first one's dimensions.
    fn collection<T>(shapes: &[T], has_z: impl Fn(&T) -> bool) -> Result<(), MappingError> {
        let Some(first) = shapes.first() else {
            return Err(MappingError::illegal_argument(EMPTY_COLLECTION));
        };
        if shapes.iter().any(|s| has_z(s) != has_z(first)) {
            return Err(MappingError::illegal_argument(
                "all elements of the collection should have the same number of dimension",
            ));
        }
        Ok(())
    }

    /// `new MultiPoint(points)`.
    ///
    /// # Errors
    /// As a geometry collection's.
    pub fn multi_point(points: Vec<Point>) -> Result<Self, MappingError> {
        Self::collection(&points, Point::has_z)?;
        Ok(Geometry::MultiPoint(points))
    }

    /// `new MultiLine(lines)`.
    ///
    /// # Errors
    /// As a geometry collection's.
    pub fn multi_line(lines: Vec<Line>) -> Result<Self, MappingError> {
        Self::collection(&lines, Line::has_z)?;
        Ok(Geometry::MultiLine(lines))
    }

    /// `new MultiPolygon(polygons)`.
    ///
    /// # Errors
    /// As a geometry collection's.
    pub fn multi_polygon(polygons: Vec<Polygon>) -> Result<Self, MappingError> {
        Self::collection(&polygons, |p| p.shell.has_z())?;
        Ok(Geometry::MultiPolygon(polygons))
    }

    /// `new GeometryCollection<>(shapes)`.
    ///
    /// # Errors
    /// As a geometry collection's.
    pub fn collection_of(shapes: Vec<Geometry>) -> Result<Self, MappingError> {
        Self::collection(&shapes, Geometry::has_z)?;
        Ok(Geometry::Collection(shapes))
    }
}

/// `Double.compare`: numeric order, `-0.0` below `0.0`, every NaN equal and
/// above everything.
pub(crate) fn java_compare(a: f64, b: f64) -> std::cmp::Ordering {
    let bits = |v: f64| {
        if v.is_nan() {
            0x7ff8_0000_0000_0000_i64
        } else {
            v.to_bits().cast_signed()
        }
    };
    a.partial_cmp(&b)
        .filter(|o| o.is_ne())
        .unwrap_or_else(|| bits(a).cmp(&bits(b)))
}

/// How a `geo_shape` field reads its values: `orientation` (true for
/// `right`), `coerce` and `ignore_z_value`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// `orientation`: true for `right` (counter-clockwise), the default.
    pub right_orientation: bool,
    /// `coerce`: close an open ring.
    pub coerce: bool,
    /// `ignore_z_value`.
    pub ignore_z: bool,
}

/// `GeometryParser.parse` on a value already read: an object is GeoJSON, a
/// string WKT, `null` none.
///
/// # Errors
/// Java's message for any other value, and each parser's.
pub fn parse(value: &Json, options: Options) -> Result<Option<Geometry>, MappingError> {
    let geometry = match value {
        Json::Null => return Ok(None),
        Json::Obj(members) => geojson::parse(members, options)?,
        Json::Str(text) => wkt::parse(text, options.coerce)?,
        _ => {
            return Err(MappingError::opensearch_parse(
                "shape must be an object consisting of type and coordinates",
            ));
        }
    };
    validate::validate(&geometry, options.ignore_z)?;
    Ok(Some(geometry))
}

/// `DistanceUnit.Distance.parseDistance`: a number with an optional unit
/// suffix, in meters; meters without one.
fn parse_distance(text: &str) -> Result<f64, MappingError> {
    const UNITS: &[(&[&str], f64)] = &[
        (&["in", "inch"], 0.0254),
        (&["yd", "yards"], 0.9144),
        (&["ft", "feet"], 0.3048),
        (&["km", "kilometers"], 1000.0),
        (&["NM", "nmi", "nauticalmiles"], 1852.0),
        (&["mm", "millimeters"], 0.001),
        (&["cm", "centimeters"], 0.01),
        (&["mi", "miles"], 1609.344),
        (&["m", "meters"], 1.0),
    ];
    let (number, meters) = UNITS
        .iter()
        .find_map(|(names, meters)| {
            names
                .iter()
                .find_map(|n| text.strip_suffix(n))
                .map(|number| (number, *meters))
        })
        .unwrap_or((text, 1.0));
    let value = crate::mapping::java_parse_double(number).ok_or_else(|| {
        // `FloatingDecimal` trims the text before it names it.
        let trimmed = number.trim_matches(|c: char| c <= ' ');
        if trimmed.is_empty() {
            MappingError::number_format_empty()
        } else {
            MappingError::number_format(trimmed)
        }
    })?;
    // `Distance.convert(METERS)`: the value times the unit, over one meter.
    Ok(value * meters)
}
