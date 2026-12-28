//! docs/specs/field-geo-shape AC-4: a parsed geometry is made ready for
//! Lucene as OpenSearch 3.10.0's `GeoShapeIndexer.prepareForIndexing` makes
//! it: points normalized, lines and polygons cut at the antimeridian by
//! `GeoLineDecomposer` and `GeoPolygonDecomposer`, holes given to their
//! pieces, collections flattened, and the decomposers' refusals with their
//! messages. Every expected line in `fixtures/geometry/prepare.tsv` was
//! written by the Java itself (`fixtures/geometry/PrepareFixtures.java`).

use crate::geometry_common;

use geometry_common::dump;
use oss_doc::geometry::{self, Options};
use oss_doc::mapping::json::Json;

const FIXTURES: &str = include_str!("../fixtures/geometry/prepare.tsv");

#[test]
fn geometries_are_prepared_as_the_java_prepares_them() {
    let options = Options {
        right_orientation: true,
        coerce: false,
        ignore_z: true,
    };
    let mut wrong = Vec::new();
    let mut rows = 0;
    for row in FIXTURES.lines() {
        let mut cols = row.splitn(3, '\t');
        let (Some(orientation), Some(wkt), Some(want)) = (cols.next(), cols.next(), cols.next())
        else {
            panic!("bad fixture row {row}");
        };
        let right = orientation == "right";
        let got = geometry::parse(&Json::Str(wkt.to_owned()), options)
            .and_then(|g| geometry::prepare(&g.expect("not null"), right));
        let got = match got {
            Ok(g) => dump(&g),
            Err(e) => format!("!{}: {}", e.ty, e.reason),
        };
        if got != want {
            wrong.push(format!("{orientation} {wkt}\n  want {want}\n  got  {got}"));
        }
        rows += 1;
    }
    assert!(rows > 600, "only {rows} rows");
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Where Java cuts a line into pieces without bound (one a turn of its
/// span, so a huge longitude runs out of heap) or loops forever (a cut
/// rounding to where it already was), the line is refused instead.
#[test]
fn lines_wrapping_without_bound_are_refused() {
    let options = Options {
        right_orientation: true,
        coerce: false,
        ignore_z: true,
    };
    for wkt in [
        "LINESTRING (1e14 0, 10 0)",
        "LINESTRING (170 0, 1e8 1)",
        "LINESTRING (0 0, 1e15 0)",
        "LINESTRING (170 0, 1e300 1)",
        "LINESTRING (1e17 0, 1.00000000000001e17 1)",
    ] {
        let got = geometry::parse(&Json::Str(wkt.to_owned()), options)
            .and_then(|g| geometry::prepare(&g.expect("not null"), true));
        match got {
            Ok(g) => panic!("{wkt} prepared as {}", dump(&g)),
            Err(e) => assert_eq!(
                format!("{}: {}", e.ty, e.reason),
                "invalid_shape_exception: line crosses the dateline too many times",
                "{wkt}"
            ),
        }
    }
    // Under the bound, a line wrapping many turns is still cut as the Java cuts it.
    let got = geometry::parse(&Json::Str("LINESTRING (0 0, 1e6 1)".to_owned()), options)
        .and_then(|g| geometry::prepare(&g.expect("not null"), true));
    assert!(got.is_ok(), "{got:?}");
}
