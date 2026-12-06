//! Walks collection members in input order without recursive calls.

use super::{Geometry, Line, Point};

impl Geometry {
    /// `hasZ`.
    #[must_use]
    pub fn has_z(&self) -> bool {
        let mut geometry = self;
        loop {
            geometry = match geometry {
                Self::Point(p) => return p.has_z(),
                Self::Line(l) => return l.has_z(),
                Self::Polygon(p) => return p.shell.has_z(),
                Self::Rectangle(r) => return !r.max_z.is_nan(),
                Self::Circle(c) => return !c.z.is_nan(),
                Self::MultiPoint(v) => return v.first().is_some_and(Point::has_z),
                Self::MultiLine(v) => return v.first().is_some_and(Line::has_z),
                Self::MultiPolygon(v) => return v.first().is_some_and(|p| p.shell.has_z()),
                Self::Collection(v) => match v.first() {
                    Some(first) => first,
                    None => return false,
                },
            };
        }
    }

    /// Visits non-collection geometries in input order.
    pub(crate) fn try_for_each_leaf<E>(
        &self,
        mut visit: impl FnMut(&Self) -> Result<(), E>,
    ) -> Result<(), E> {
        let mut members = std::slice::from_ref(self).iter();
        let mut parents = Vec::new();
        loop {
            match members.next() {
                Some(Self::Collection(shapes)) if !shapes.is_empty() => {
                    // ALLOC: one borrowed iterator per collection level, bounded by the parsed value.
                    parents.push(members);
                    members = shapes.iter();
                }
                Some(Self::Collection(_)) => {}
                Some(leaf) => visit(leaf)?,
                None => {
                    let Some(parent) = parents.pop() else {
                        return Ok(());
                    };
                    members = parent;
                }
            }
        }
    }
}
