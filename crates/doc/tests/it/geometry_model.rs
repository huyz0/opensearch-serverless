//! docs/specs/field-geo-shape AC-3: the geometry constructors refuse what
//! `libs/geo`'s constructors refuse, with their messages, including the
//! checks no parser can reach because the parsers build matched arrays.

use oss_doc::geometry::{Geometry, Line, Point, Polygon, Rectangle};

fn refused<T: std::fmt::Debug>(r: Result<T, oss_doc::mapping::MappingError>) -> String {
    let e = r.expect_err("refused");
    format!("{}: {}", e.ty, e.reason)
}

#[test]
fn a_line_needs_matched_arrays_of_two_points_or_more() {
    assert_eq!(
        refused(Line::new(vec![1.0, 2.0], vec![1.0], None)),
        "illegal_argument_exception: x and y must be equal length"
    );
    assert_eq!(
        refused(Line::new(vec![1.0, 2.0], vec![1.0, 2.0], Some(vec![1.0]))),
        "illegal_argument_exception: z and x must be equal length"
    );
    assert_eq!(
        refused(Line::new(vec![1.0], vec![1.0], None)),
        "illegal_argument_exception: at least two points in the line is required"
    );
    let line = Line::new(vec![1.0, 2.0], vec![3.0, 4.0], Some(vec![5.0, 6.0])).unwrap();
    assert!(line.has_z());
    assert_eq!(line.z_at(1), 6.0);
}

#[test]
fn has_z_is_the_first_member_s() {
    let flat = Line::ring(vec![0.0, 1.0, 1.0, 0.0], vec![0.0, 0.0, 1.0, 0.0], None).unwrap();
    let polygon = Polygon::new(flat.clone(), Vec::new()).unwrap();
    assert!(!Geometry::Polygon(polygon.clone()).has_z());
    assert!(!Geometry::MultiPolygon(vec![polygon]).has_z());
    assert!(!Geometry::MultiLine(vec![flat]).has_z());
    assert!(!Geometry::Rectangle(Rectangle::new(0.0, 1.0, 1.0, 0.0).unwrap()).has_z());
    assert!(Geometry::Point(Point::new(1.0, 2.0, 3.0)).has_z());
    assert!(!Geometry::MultiPoint(Vec::new()).has_z());
}
