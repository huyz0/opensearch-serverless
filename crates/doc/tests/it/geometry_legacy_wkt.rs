//! docs/specs/field-geo-shape AC-7: a query's inline WKT shape read as
//! `GeoWKTParser` reads it, then built as each builder's `buildGeometry`
//! builds it. Expectations are read off `GeoWKTParser.java` and the
//! builders; the tokenizer is checked against the JDK's own by a unit test.

use crate::geometry_common;

use geometry_common::legacy_wkt;

#[track_caller]
fn check(cases: &[(&str, &str)]) {
    for (text, want) in cases {
        assert_eq!(legacy_wkt(text), *want, "for {text:?}");
    }
}

const SQUARE: &str = "(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)";

#[test]
fn each_shape_type_builds_its_geometry_without_altitude() {
    let polygon = format!("POLYGON{{[{SQUARE}]}}");
    let multipolygon = format!(
        "MULTIPOLYGON<POLYGON{{[{SQUARE}]}};POLYGON{{[(5.0 5.0 NaN),(6.0 5.0 NaN),(6.0 6.0 NaN),(5.0 5.0 NaN)]}}>"
    );
    check(&[
        ("POINT (1 2)", "POINT(1.0 2.0 NaN)"),
        ("point(1 2 3)", "POINT(1.0 2.0 NaN)"),
        (
            "MULTIPOINT (1 2, (3 4), 5 6 7)",
            "exception: unable to add coordinate to CoordinateBuilder: coordinate dimensions do not match. Expected [2] but found [3]",
        ),
        (
            "MultiPoint ((1 2), 3 4)",
            "MULTIPOINT<POINT(1.0 2.0 NaN);POINT(3.0 4.0 NaN)>",
        ),
        ("LINESTRING (0 0, 1 1)", "LINE[(0.0 0.0 NaN),(1.0 1.0 NaN)]"),
        (
            "MULTILINESTRING ((0 0, 1 1), (2 2 2, 3 3 3))",
            "MULTILINE<LINE[(0.0 0.0 NaN),(1.0 1.0 NaN)];LINE[(2.0 2.0 NaN),(3.0 3.0 NaN)]>",
        ),
        ("POLYGON ((0 0, 1 0, 1 1, 0 0))", &polygon),
        (
            "POLYGON ((0 0, 10 0, 10 10, 0 0), (1 1, 2 1, 2 2, 1 1))",
            "POLYGON{[(0.0 0.0 NaN),(10.0 0.0 NaN),(10.0 10.0 NaN),(0.0 0.0 NaN)]|[(1.0 1.0 NaN),(2.0 1.0 NaN),(2.0 2.0 NaN),(1.0 1.0 NaN)]}",
        ),
        (
            "MULTIPOLYGON (((0 0, 1 0, 1 1, 0 0)), ((5 5, 6 5, 6 6, 5 5)))",
            &multipolygon,
        ),
        (
            "BBOX (-10, 10, 10, -10)",
            "BBOX(-10.0 10.0 10.0 -10.0 NaN NaN)",
        ),
        (
            "envelope (-10, 10, 10, -10)",
            "BBOX(-10.0 10.0 10.0 -10.0 NaN NaN)",
        ),
        (
            "GEOMETRYCOLLECTION (POINT (1 2), GEOMETRYCOLLECTION (LINESTRING (0 0, 1 1)))",
            "COLLECTION<POINT(1.0 2.0 NaN);COLLECTION<LINE[(0.0 0.0 NaN),(1.0 1.0 NaN)]>>",
        ),
        // Each ring has its own coordinate list, and the build drops the
        // altitudes, so rings of other dimensions mix.
        (
            "POLYGON ((0 0, 1 0, 1 1, 0 0), (0 0 1, 1 0 1, 1 1 1, 0 0 1))",
            "POLYGON{[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]|[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]}",
        ),
        // `-0.0` equals `0.0`, so the ring closes.
        (
            "POLYGON ((-0.0 0, 1 0, 1 1, 0 0))",
            "POLYGON{[(-0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]}",
        ),
    ]);
}

#[test]
fn empty_is_no_shape_except_for_multipoint_and_multilinestring() {
    check(&[
        ("POINT EMPTY", "null"),
        ("LINESTRING empty", "null"),
        ("POLYGON EMPTY", "null"),
        ("MULTIPOLYGON EMPTY", "null"),
        ("BBOX EMPTY", "null"),
        ("GEOMETRYCOLLECTION EMPTY", "null"),
        ("MULTIPOINT EMPTY", "MULTIPOINT<>"),
        ("MULTILINESTRING EMPTY", "MULTILINE<>"),
        (
            "MULTILINESTRING ((0 0, 1 1), EMPTY)",
            "parse_exception: geo_shape [multilinestring] cannot have a null or EMPTY member",
        ),
        (
            "GEOMETRYCOLLECTION (POINT EMPTY)",
            "parse_exception: geo_shape [geometrycollection] cannot have a null or EMPTY member",
        ),
        (
            "POLYGON (EMPTY)",
            "parse_exception: geo_shape [polygon] cannot have an EMPTY member",
        ),
        (
            "POLYGON ((0 0, 1 0, 1 1, 0 0), EMPTY)",
            "parse_exception: geo_shape [polygon] cannot have an EMPTY member",
        ),
        (
            "MULTIPOLYGON (EMPTY)",
            "parse_exception: geo_shape [multipolygon] cannot have an EMPTY member",
        ),
        // An `EMPTY` member fails only once the shape is built, after the
        // whole string is read.
        (
            "GEOMETRYCOLLECTION (POINT EMPTY, POINT (1 x))",
            "parse_exception: invalid number found: x",
        ),
    ]);
}

#[test]
fn numbers_read_as_double_parse_double_reads_them() {
    check(&[
        ("POINT (1 NaN)", "POINT(1.0 NaN NaN)"),
        (
            "POINT (nan -nAn)",
            "parse_exception: invalid number found: -nAn",
        ),
        ("POINT (-NaN +NaN)", "POINT(NaN NaN NaN)"),
        ("POINT (0x1p3 -Infinity)", "POINT(8.0 -Infinity NaN)"),
        ("POINT (+1e2 .5)", "POINT(100.0 0.5 NaN)"),
        ("POINT (1d 2f)", "POINT(1.0 2.0 NaN)"),
        ("POINT (1 x)", "parse_exception: invalid number found: x"),
        (
            "POINT (EMPTY 1)",
            "parse_exception: invalid number found: EMPTY",
        ),
    ]);
}

#[test]
fn malformed_text_fails_as_the_parser_fails() {
    check(&[
        (
            "",
            "parse_exception: expected word but found: END-OF-STREAM",
        ),
        ("*", "parse_exception: expected word but found: '*'"),
        (
            "TRIANGLE (1 2)",
            "illegal_argument_exception: unknown geo_shape [TRIANGLE]",
        ),
        (
            "EMPTY",
            "illegal_argument_exception: unknown geo_shape [EMPTY]",
        ),
        ("(", "illegal_argument_exception: unknown geo_shape [(]"),
        (")", "illegal_argument_exception: unknown geo_shape [)]"),
        (",", "illegal_argument_exception: unknown geo_shape [,]"),
        (
            "CIRCLE (0 0 10)",
            "illegal_argument_exception: Unknown geometry type: circle",
        ),
        (
            "POINT (1 2) x",
            "parse_exception: expected end of WKT string but found additional text: x",
        ),
        (
            "POINT (1 2))",
            "parse_exception: expected end of WKT string but found additional text: ')'",
        ),
        (
            "POINT 1 2",
            "parse_exception: expected EMPTY or ( but found: 1",
        ),
        (
            "POINT (1 2",
            "parse_exception: expected word but found: END-OF-STREAM",
        ),
        (
            "POINT (1 2 3 4)",
            "parse_exception: expected ) but found: 4",
        ),
        (
            "POINT (1, 2)",
            "parse_exception: expected number but found: ','",
        ),
        (
            "BBOX (1 2, 3, 4)",
            "parse_exception: expected , but found: 2",
        ),
        (
            "MULTIPOINT (1 2,, 3 4)",
            "parse_exception: expected , or ) but found: 3",
        ),
        (
            "MULTIPOINT ((1 2 ,3 4))",
            "parse_exception: expected ) but found: ','",
        ),
        (
            "MULTIPOINT ()",
            "parse_exception: expected word but found: END-OF-STREAM",
        ),
        (
            "MULTIPOINT ())",
            "illegal_argument_exception: cannot create point collection with empty set of points",
        ),
        (
            "LINESTRING ())",
            "illegal_argument_exception: cannot create point collection with empty set of points",
        ),
        (
            "LINESTRING (0 0)",
            "illegal_argument_exception: invalid number of points in LineString (found [1] - must be >= 2)",
        ),
        (
            "LINESTRING (0 0, 1 1 1)",
            "exception: unable to add coordinate to CoordinateBuilder: coordinate dimensions do not match. Expected [2] but found [3]",
        ),
        (
            "POLYGON ((0 0, 1 0, 1 1, 0 1))",
            "parse_exception: invalid LinearRing found (coordinates are not closed)",
        ),
        (
            "POLYGON ((NaN 0, 1 0, 1 1, NaN 0))",
            "parse_exception: invalid LinearRing found (coordinates are not closed)",
        ),
        (
            "POLYGON ((0 0, 1 0, 0 0))",
            "parse_exception: invalid number of points in LinearRing (found [3] - must be >= 4)",
        ),
        (
            "POLYGON ((0 0, 1 0, 1 1))",
            "parse_exception: invalid number of points in LinearRing (found [3] - must be >= 4)",
        ),
    ]);
}

#[test]
fn blanks_and_comments_are_the_tokenizer_s() {
    check(&[
        ("\u{1}POINT\u{1f}(1\u{0}2)", "POINT(1.0 2.0 NaN)"),
        ("POINT # a comment\n(1 2) # another", "POINT(1.0 2.0 NaN)"),
        (
            "POINT (1 2)#x\r)",
            "parse_exception: expected end of WKT string but found additional text: ')'",
        ),
        (
            "POINT (\u{7f}1 2)",
            "parse_exception: expected number but found: '\u{7f}'",
        ),
    ]);
}

#[test]
fn build_refusals_follow_every_parse_refusal() {
    check(&[
        (
            "BBOX (0, 10, 1, 5)",
            "illegal_argument_exception: max y cannot be less than min x",
        ),
        (
            "GEOMETRYCOLLECTION (BBOX (0, 10, 1, 5), POINT (x 1))",
            "parse_exception: invalid number found: x",
        ),
    ]);
}

#[test]
fn collections_nest_at_most_a_hundred_deep() {
    let nested = |n: usize| {
        format!(
            "{}POINT (1 2){}",
            "GEOMETRYCOLLECTION (".repeat(n),
            ")".repeat(n)
        )
    };
    assert!(legacy_wkt(&nested(100)).starts_with("COLLECTION<COLLECTION<"));
    assert_eq!(
        legacy_wkt(&nested(101)),
        "unsupported_mapping: a geo_shape nested more than 100 levels deep"
    );
}
