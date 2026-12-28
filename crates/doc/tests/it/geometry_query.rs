//! docs/specs/field-geo-shape AC-8: the decomposers as the `geo_shape`
//! query calls them (`geometry::query_lines`, `query_polygons`) cut a
//! query's lines and polygons into the pieces `prepareForIndexing` gives
//! with the right orientation, on every row of `fixtures/geometry/prepare.tsv`
//! (written by the Java itself), each piece then Lucene's.

use lucene_util::geo::{Line as LuceneLine, Polygon as LucenePolygon};
use oss_doc::geometry::{self, Geometry, Line, Options, Polygon};
use oss_doc::mapping::json::Json;

const FIXTURES: &str = include_str!("../fixtures/geometry/prepare.tsv");

const OPTIONS: Options = Options {
    right_orientation: true,
    coerce: false,
    ignore_z: true,
};

fn bits(v: &[f64]) -> Vec<u64> {
    v.iter().map(|x| x.to_bits()).collect()
}

fn same_line(lucene: &LuceneLine, line: &Line) -> bool {
    bits(lucene.lats()) == bits(&line.y) && bits(lucene.lons()) == bits(&line.x)
}

fn same_polygon(lucene: &LucenePolygon, polygon: &Polygon) -> bool {
    bits(lucene.poly_lats()) == bits(&polygon.shell.y)
        && bits(lucene.poly_lons()) == bits(&polygon.shell.x)
        && lucene.holes().len() == polygon.holes.len()
        && lucene
            .holes()
            .iter()
            .zip(&polygon.holes)
            .all(|(l, h)| bits(l.poly_lats()) == bits(&h.y) && bits(l.poly_lons()) == bits(&h.x))
}

/// The rows read with the right orientation: each one's geometry.
fn rows() -> impl Iterator<Item = (String, Geometry)> {
    FIXTURES.lines().filter_map(|row| {
        let mut cols = row.splitn(3, '\t');
        let (orientation, wkt) = (cols.next()?, cols.next()?);
        if orientation != "right" {
            return None;
        }
        let parsed = geometry::parse(&Json::Str(wkt.to_owned()), OPTIONS).ok()??;
        Some((wkt.to_owned(), parsed))
    })
}

fn prepared_polygons(g: &Geometry) -> Vec<Polygon> {
    match g {
        Geometry::Polygon(p) => vec![p.clone()],
        Geometry::MultiPolygon(ps) => ps.clone(),
        Geometry::Collection(c) if c.is_empty() => Vec::new(),
        other => panic!("not polygons: {other:?}"),
    }
}

fn prepared_lines(g: &Geometry) -> Vec<Line> {
    match g {
        Geometry::Line(l) => vec![l.clone()],
        Geometry::MultiLine(ls) => ls.clone(),
        Geometry::Collection(c) if c.is_empty() => Vec::new(),
        other => panic!("not lines: {other:?}"),
    }
}

#[test]
fn query_polygons_are_cut_with_the_right_orientation() {
    let mut compared = 0;
    for (wkt, g) in rows() {
        let polygons = match &g {
            Geometry::Polygon(p) => vec![p.clone()],
            Geometry::MultiPolygon(ps) => ps.clone(),
            _ => continue,
        };
        let got = geometry::query_polygons(&polygons);
        match (geometry::prepare(&g, true), got) {
            (Ok(want), Ok(got)) => {
                let want = prepared_polygons(&want);
                assert_eq!(got.len(), want.len(), "{wkt}");
                for (l, p) in got.iter().zip(&want) {
                    assert!(same_polygon(l, p), "{wkt}: {l:?} != {p:?}");
                }
                compared += 1;
            }
            (Err(want), Err(got)) => {
                assert_eq!((got.ty, got.reason), (want.ty, want.reason), "{wkt}")
            }
            // Lucene refuses a piece `prepare` keeps: a coordinate beyond range.
            (Ok(_), Err(got)) => assert_eq!(got.ty, "illegal_argument_exception", "{wkt}: {got:?}"),
            (Err(want), Ok(_)) => panic!("{wkt}: prepare refused with {want:?}"),
        }
    }
    assert!(compared > 300, "polygons compared: {compared}");
}

#[test]
fn query_lines_are_cut_at_the_dateline() {
    let mut compared = 0;
    for (wkt, g) in rows() {
        let lines = match &g {
            Geometry::Line(l) => vec![l.clone()],
            Geometry::MultiLine(ls) => ls.clone(),
            _ => continue,
        };
        match (geometry::prepare(&g, true), geometry::query_lines(&lines)) {
            (Ok(want), Ok(got)) => {
                let want = prepared_lines(&want);
                assert_eq!(got.len(), want.len(), "{wkt}");
                for (l, p) in got.iter().zip(&want) {
                    assert!(same_line(l, p), "{wkt}: {l:?} != {p:?}");
                }
                compared += 1;
            }
            (Err(want), Err(got)) => {
                assert_eq!((got.ty, got.reason), (want.ty, want.reason), "{wkt}")
            }
            (Ok(_), Err(got)) => assert_eq!(got.ty, "illegal_argument_exception", "{wkt}: {got:?}"),
            (Err(want), Ok(_)) => panic!("{wkt}: prepare refused with {want:?}"),
        }
    }
    assert!(compared > 100, "lines compared: {compared}");
}

#[test]
fn rectangles_and_circles_are_equal_as_double_compare_has_them() {
    use oss_doc::geometry::{Circle, Rectangle};
    let r = |min_x: f64| Rectangle::new(min_x, 1.0, 1.0, 0.0).expect("box");
    assert_eq!(r(0.0), r(0.0));
    assert_ne!(r(0.0), r(-0.0));
    assert_eq!(Rectangle::EMPTY, Rectangle::EMPTY);
    let c = |x: f64, radius: f64| Circle::new(x, 0.0, f64::NAN, radius).expect("circle");
    assert_eq!(c(1.0, 5.0), c(1.0, 5.0));
    assert_ne!(c(0.0, 5.0), c(-0.0, 5.0));
    assert_ne!(c(1.0, 5.0), c(1.0, 6.0));
}
