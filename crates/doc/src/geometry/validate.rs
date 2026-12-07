//! `StandardValidator`: with `ignore_z_value` false, a geometry may hold no
//! altitude.

use super::{Geometry, Line, Polygon};
use crate::mapping::MappingError;
use crate::mapping::json::java_double;

impl Geometry {
    /// The altitudes this geometry holds, for `StandardValidator`.
    fn each_z(
        &self,
        f: &mut dyn FnMut(f64) -> Result<(), MappingError>,
    ) -> Result<(), MappingError> {
        let line = |l: &Line, f: &mut dyn FnMut(f64) -> Result<(), MappingError>| {
            (0..l.len()).try_for_each(|i| f(l.z_at(i)))
        };
        match self {
            Geometry::Point(p) => f(p.z),
            Geometry::Circle(c) => f(c.z),
            Geometry::Rectangle(r) => f(r.min_z).and_then(|()| f(r.max_z)),
            Geometry::Line(l) => line(l, f),
            Geometry::MultiPoint(v) => v.iter().try_for_each(|p| f(p.z)),
            Geometry::MultiLine(v) => v.iter().try_for_each(|l| line(l, f)),
            Geometry::Polygon(p) => polygon_z(p, f),
            Geometry::MultiPolygon(v) => v.iter().try_for_each(|p| polygon_z(p, f)),
            Geometry::Collection(_) => self.try_for_each_leaf(|g| g.each_z(f)),
        }
    }
}

fn polygon_z(
    p: &Polygon,
    f: &mut dyn FnMut(f64) -> Result<(), MappingError>,
) -> Result<(), MappingError> {
    std::iter::once(&p.shell)
        .chain(&p.holes)
        .try_for_each(|l| (0..l.len()).try_for_each(|i| f(l.z_at(i))))
}

/// `StandardValidator.validate`: with `ignore_z_value` false, no altitude.
pub(super) fn validate(geometry: &Geometry, ignore_z: bool) -> Result<(), MappingError> {
    if ignore_z {
        return Ok(());
    }
    geometry.each_z(&mut |z| {
        if z.is_nan() {
            Ok(())
        } else {
            // ALLOC: error path; one message.
            Err(MappingError::illegal_argument(&format!(
                "found Z value [{}] but [ignore_z_value] parameter is [false]",
                java_double(z)
            )))
        }
    })
}
