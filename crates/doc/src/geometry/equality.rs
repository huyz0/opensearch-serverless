//! The geometries' `equals`: `Double.compare` on each coordinate, so `NaN`
//! equals `NaN` and `0.0` is not `-0.0`.

use super::{Circle, Point, Rectangle, same};

impl PartialEq for Point {
    /// `Point.equals`.
    fn eq(&self, o: &Self) -> bool {
        self.empty == o.empty && same(self.y, o.y) && same(self.x, o.x) && same(self.z, o.z)
    }
}

impl PartialEq for Rectangle {
    /// `Rectangle.equals`, by `Double.compare` on each bound.
    fn eq(&self, o: &Self) -> bool {
        self.empty == o.empty
            && same(self.min_x, o.min_x)
            && same(self.max_x, o.max_x)
            && same(self.max_y, o.max_y)
            && same(self.min_y, o.min_y)
            && same(self.min_z, o.min_z)
            && same(self.max_z, o.max_z)
    }
}

impl PartialEq for Circle {
    /// `Circle.equals`, by `Double.compare` on each value.
    fn eq(&self, o: &Self) -> bool {
        self.empty == o.empty
            && same(self.x, o.x)
            && same(self.y, o.y)
            && same(self.z, o.z)
            && same(self.radius_meters, o.radius_meters)
    }
}
