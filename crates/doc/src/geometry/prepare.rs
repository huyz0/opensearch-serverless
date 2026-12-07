//! `GeoShapeIndexer.prepareForIndexing`: a parsed geometry made ready for
//! Lucene. Points are normalized, lines and polygons cut at the antimeridian,
//! collections flattened, and a collection of one member unwrapped.

use super::line_split::split_lines;
use super::normalize::normalize_point;
use super::polygon_split::split_polygons;
use super::{Geometry, MappingError, Point};

/// `prepareForIndexing`; `orientation` is the mapping's (true for `right`).
///
/// # Errors
/// A circle, which `geo_shape` does not index, and the decomposers'
/// refusals of a malformed polygon.
pub fn prepare(geometry: &Geometry, orientation: bool) -> Result<Geometry, MappingError> {
    Ok(match geometry {
        Geometry::Circle(_) => {
            return Err(MappingError::unsupported_operation(
                "circle geometry is not supported",
            ));
        }
        Geometry::Collection(shapes) => prepare_collection(shapes, orientation)?,
        Geometry::Line(line) => lines(std::slice::from_ref(line))?,
        Geometry::MultiLine(multi) => lines(multi)?,
        Geometry::MultiPoint(points) => match points.as_slice() {
            [] => Geometry::MultiPoint(Vec::new()),
            [one] => Geometry::Point(point(one)),
            many => Geometry::multi_point(many.iter().map(point).collect())?,
        },
        Geometry::Polygon(polygon) => polygons(std::slice::from_ref(polygon), orientation)?,
        Geometry::MultiPolygon(multi) => polygons(multi, orientation)?,
        Geometry::Point(p) => Geometry::Point(point(p)),
        Geometry::Rectangle(r) => Geometry::Rectangle(*r),
    })
}

struct Collection<'a> {
    remaining: std::slice::Iter<'a, Geometry>,
    prepared: Vec<Geometry>,
}

impl<'a> Collection<'a> {
    fn new(members: &'a [Geometry]) -> Self {
        Self {
            remaining: members.iter(),
            prepared: Vec::new(),
        }
    }

    fn push(&mut self, member: Geometry) {
        // ALLOC: one prepared geometry per completed input member.
        self.prepared.push(member);
    }

    fn finish(mut self) -> Result<Geometry, MappingError> {
        match self.prepared.len() {
            0 => Ok(Geometry::Collection(self.prepared)),
            1 => Ok(self.prepared.swap_remove(0)),
            _ => Geometry::collection_of(self.prepared),
        }
    }
}

fn prepare_collection(shapes: &[Geometry], orientation: bool) -> Result<Geometry, MappingError> {
    let mut current = Collection::new(shapes);
    let mut parents = Vec::new();
    loop {
        match current.remaining.next() {
            Some(Geometry::Collection(members)) => {
                // ALLOC: one frame per collection level, bounded by the parsed value.
                parents.push(current);
                current = Collection::new(members);
            }
            Some(leaf) => current.push(prepare(leaf, orientation)?),
            None => {
                let prepared = current.finish()?;
                let Some(parent) = parents.pop() else {
                    return Ok(prepared);
                };
                current = parent;
                current.push(prepared);
            }
        }
    }
}

/// A point normalized, its altitude dropped.
fn point(p: &Point) -> Point {
    let (lon, lat) = normalize_point(p.x, p.y, true, true);
    Point::new(lon, lat, f64::NAN)
}

fn lines(input: &[super::Line]) -> Result<Geometry, MappingError> {
    // ALLOC: one line a piece, bounded by the input's points.
    let mut out = Vec::new();
    split_lines(input, &mut out)?;
    Ok(match out.len() {
        0 => Geometry::Collection(Vec::new()),
        1 => Geometry::Line(out.swap_remove(0)),
        _ => Geometry::multi_line(out)?,
    })
}

fn polygons(input: &[super::Polygon], orientation: bool) -> Result<Geometry, MappingError> {
    // ALLOC: one polygon a piece, bounded by the input's points.
    let mut out = Vec::new();
    split_polygons(input, orientation, &mut out)?;
    Ok(match out.len() {
        0 => Geometry::Collection(Vec::new()),
        1 => Geometry::Polygon(out.swap_remove(0)),
        _ => Geometry::multi_polygon(out)?,
    })
}
