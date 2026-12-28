//! What the geometry tests share: the dump `fixtures/geometry/WktFixtures.java`
//! writes of a geometry, so a Rust geometry compares with the Java's as text,
//! and the GeoJSON tests' reading of a value to that text or its error chain.

#![allow(dead_code)]

use oss_doc::geometry::{self, Geometry, Line, Options, Polygon};
use oss_doc::mapping::MappingError;
use oss_doc::mapping::json::{self, java_double};

/// Java's `Double.toString` of each coordinate, as the generator writes them.
fn point(x: f64, y: f64, z: f64) -> String {
    format!("({} {} {})", java_double(x), java_double(y), java_double(z))
}

fn line(l: &Line) -> String {
    let z = |i: usize| l.z.as_ref().map_or(f64::NAN, |z| z[i]);
    let points: Vec<String> = (0..l.x.len())
        .map(|i| point(l.x[i], l.y[i], z(i)))
        .collect();
    format!("[{}]", points.join(","))
}

fn polygon(p: &Polygon) -> String {
    let mut out = format!("{{{}", line(&p.shell));
    for hole in &p.holes {
        out.push('|');
        out.push_str(&line(hole));
    }
    out.push('}');
    out
}

fn members<T>(name: &str, items: &[T], f: impl Fn(&T) -> String) -> String {
    let parts: Vec<String> = items.iter().map(f).collect();
    format!("{name}<{}>", parts.join(";"))
}

/// The generator's dump of a geometry.
pub fn dump(g: &Geometry) -> String {
    match g {
        Geometry::Point(p) if p.empty => "POINT EMPTY".to_owned(),
        Geometry::Point(p) => format!("POINT{}", point(p.x, p.y, p.z)),
        Geometry::Circle(c) if c.empty => "CIRCLE EMPTY".to_owned(),
        Geometry::Circle(c) => format!(
            "CIRCLE{}{}",
            point(c.x, c.y, c.z),
            java_double(c.radius_meters)
        ),
        Geometry::Rectangle(r) if r.empty => "BBOX EMPTY".to_owned(),
        Geometry::Rectangle(r) => format!(
            "BBOX({} {} {} {} {} {})",
            java_double(r.min_x),
            java_double(r.max_x),
            java_double(r.max_y),
            java_double(r.min_y),
            java_double(r.min_z),
            java_double(r.max_z)
        ),
        Geometry::Line(l) if l.is_empty() => "LINE EMPTY".to_owned(),
        Geometry::Line(l) => format!("LINE{}", line(l)),
        Geometry::Polygon(p) if p.is_empty() => "POLYGON EMPTY".to_owned(),
        Geometry::Polygon(p) => format!("POLYGON{}", polygon(p)),
        Geometry::MultiPoint(v) => members("MULTIPOINT", v, |p| dump(&Geometry::Point(*p))),
        Geometry::MultiLine(v) => members("MULTILINE", v, |l| dump(&Geometry::Line(l.clone()))),
        Geometry::MultiPolygon(v) => {
            members("MULTIPOLYGON", v, |p| dump(&Geometry::Polygon(p.clone())))
        }
        Geometry::Collection(v) => dump_collection(v),
    }
}

fn dump_collection(shapes: &[Geometry]) -> String {
    let mut out = String::from("COLLECTION<");
    let mut current = shapes.iter().peekable();
    let mut parents = Vec::new();
    loop {
        match current.next() {
            Some(Geometry::Collection(members)) => {
                out.push_str("COLLECTION<");
                parents.push(current);
                current = members.iter().peekable();
                continue;
            }
            Some(shape) => out.push_str(&dump(shape)),
            None => {
                out.push('>');
                let Some(parent) = parents.pop() else {
                    return out;
                };
                current = parent;
            }
        }
        if current.peek().is_some() {
            out.push(';');
        }
    }
}

/// The mapping's defaults: `orientation: right`, no `coerce`, `ignore_z_value`.
pub const DEFAULT: Options = Options {
    right_orientation: true,
    coerce: false,
    ignore_z: true,
};

pub const COERCE: Options = Options {
    coerce: true,
    ..DEFAULT
};

/// The error and its causes, one `type: reason` a line, outermost first.
pub fn chain(e: &MappingError) -> String {
    let mut out = format!("{}: {}", e.ty, e.reason);
    let mut cause = e.caused_by.as_deref();
    while let Some(c) = cause {
        out.push_str(&format!("\n{}: {}", c.ty, c.reason));
        cause = c.caused_by.as_deref();
    }
    out
}

pub fn read(text: &str, options: Options) -> String {
    let value = json::parse(text.as_bytes()).expect("test JSON parses");
    match geometry::parse(&value, options) {
        Ok(Some(g)) => dump(&g),
        Ok(None) => "null".to_owned(),
        Err(e) => chain(&e),
    }
}

#[track_caller]
pub fn check(text: &str, options: Options, want: &str) {
    assert_eq!(read(text, options), want, "for {text}");
}

pub const BUILD: &str =
    "x_content_parse_exception: Failed to build [geojson] after last required field arrived";
pub const COORDS: &str = "x_content_parse_exception: [geojson] failed to parse field [coordinates]";

/// The query's legacy reading of `value`: its dump, `null`, or its error chain.
pub fn legacy_value(value: &json::Json) -> String {
    match geometry::parse_legacy(value) {
        Ok(Some(g)) => dump(&g),
        Ok(None) => "null".to_owned(),
        Err(e) => chain(&e),
    }
}

/// The legacy reading of the JSON `text`.
pub fn legacy(text: &str) -> String {
    legacy_value(&json::parse(text.as_bytes()).expect("test JSON parses"))
}

/// The legacy reading of the WKT string `wkt`.
pub fn legacy_wkt(wkt: &str) -> String {
    legacy_value(&json::Json::Str(wkt.to_owned()))
}
