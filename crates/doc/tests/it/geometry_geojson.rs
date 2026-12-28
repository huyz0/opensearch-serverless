//! docs/specs/field-geo-shape AC-1: a GeoJSON value reads as OpenSearch
//! 3.10.0's `GeoJson.fromXContent` reads it. The Java needs the server's
//! classpath, so unlike WKT's these expectations are read off `GeoJson.java`,
//! `ConstructingObjectParser.java` and `ObjectParser.java`, not generated;
//! each names the Java line it follows. Java prefixes an
//! `XContentParseException` with the token's location, which these leave out.

use crate::geometry_common;

use geometry_common::{BUILD, COERCE, COORDS, DEFAULT, check};
use oss_doc::geometry::Options;

#[test]
fn each_shape_type_builds_its_geometry() {
    check(
        r#"{"type":"Point","coordinates":[100.0,0.0]}"#,
        DEFAULT,
        "POINT(100.0 0.0 NaN)",
    );
    // `ShapeType.forName` upper-cases the name.
    check(
        r#"{"type":"pOiNt","coordinates":[1,2,3]}"#,
        DEFAULT,
        "POINT(1.0 2.0 3.0)",
    );
    check(
        r#"{"type":"MultiPoint","coordinates":[[1,2],[3,4]]}"#,
        DEFAULT,
        "MULTIPOINT<POINT(1.0 2.0 NaN);POINT(3.0 4.0 NaN)>",
    );
    check(
        r#"{"type":"LineString","coordinates":[[1,2],[3,4]]}"#,
        DEFAULT,
        "LINE[(1.0 2.0 NaN),(3.0 4.0 NaN)]",
    );
    check(
        r#"{"type":"MultiLineString","coordinates":[[[1,2],[3,4]],[[5,6],[7,8]]]}"#,
        DEFAULT,
        "MULTILINE<LINE[(1.0 2.0 NaN),(3.0 4.0 NaN)];LINE[(5.0 6.0 NaN),(7.0 8.0 NaN)]>",
    );
    check(
        r#"{"type":"Polygon","coordinates":[[[0,0],[10,0],[10,10],[0,0]],[[2,2],[3,2],[3,3],[2,2]]]}"#,
        DEFAULT,
        "POLYGON{[(0.0 0.0 NaN),(10.0 0.0 NaN),(10.0 10.0 NaN),(0.0 0.0 NaN)]|[(2.0 2.0 NaN),(3.0 2.0 NaN),(3.0 3.0 NaN),(2.0 2.0 NaN)]}",
    );
    check(
        r#"{"type":"MultiPolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]]]]}"#,
        DEFAULT,
        "MULTIPOLYGON<POLYGON{[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]}>",
    );
    // `asRectangle`: the upper-left corner, then the lower-right.
    check(
        r#"{"type":"envelope","coordinates":[[0,5],[10,1]]}"#,
        DEFAULT,
        "BBOX(0.0 10.0 5.0 1.0 NaN NaN)",
    );
    check(
        r#"{"type":"bbox","coordinates":[[0,5],[10,1]]}"#,
        DEFAULT,
        "BBOX(0.0 10.0 5.0 1.0 NaN NaN)",
    );
    // `radius.convert(METERS)`.
    check(
        r#"{"type":"circle","coordinates":[1,2],"radius":"2km"}"#,
        DEFAULT,
        "CIRCLE(1.0 2.0 NaN)2000.0",
    );
    check(
        r#"{"type":"circle","coordinates":[1,2],"radius":"10"}"#,
        DEFAULT,
        "CIRCLE(1.0 2.0 NaN)10.0",
    );
    check(
        r#"{"type":"GeometryCollection","geometries":[{"type":"Point","coordinates":[1,2]},{"type":"LineString","coordinates":[[1,2],[3,4]]}]}"#,
        DEFAULT,
        "COLLECTION<POINT(1.0 2.0 NaN);LINE[(1.0 2.0 NaN),(3.0 4.0 NaN)]>",
    );
    // `declareObjectArray` takes a single object too.
    check(
        r#"{"type":"GeometryCollection","geometries":{"type":"Point","coordinates":[1,2]}}"#,
        DEFAULT,
        "COLLECTION<POINT(1.0 2.0 NaN)>",
    );
    // Unknown fields are ignored: the parser is built with `ignoreUnknownFields`.
    check(
        r#"{"type":"Point","coordinates":[1,2],"crs":{"x":1},"bbox":[1]}"#,
        DEFAULT,
        "POINT(1.0 2.0 NaN)",
    );
    // `null` is no value; any other non-object non-string is refused.
    check("null", DEFAULT, "null");
    check(
        "12",
        DEFAULT,
        "parse_exception: shape must be an object consisting of type and coordinates",
    );
}

#[test]
fn orientation_and_coerce_shape_the_rings() {
    let open = r#"[[[0,0],[1,0],[1,1],[0,1]]]"#;
    check(
        &format!(r#"{{"type":"Polygon","coordinates":{open}}}"#),
        COERCE,
        "POLYGON{[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 1.0 NaN),(0.0 0.0 NaN)]}",
    );
    // Without `coerce`, the `LinearRing` constructor refuses an open ring.
    check(
        &format!(r#"{{"type":"Polygon","coordinates":{open}}}"#),
        DEFAULT,
        &format!(
            "{BUILD}\nillegal_argument_exception: first and last points of the linear ring must be the same (it must close itself): x[0]=0.0 x[3]=0.0 y[0]=0.0 y[3]=1.0"
        ),
    );
    // The altitude is closed with the ring.
    check(
        r#"{"type":"Polygon","coordinates":[[[0,0,1],[1,0,2],[1,1,3]]]}"#,
        COERCE,
        "POLYGON{[(0.0 0.0 1.0),(1.0 0.0 2.0),(1.0 1.0 3.0),(0.0 0.0 1.0)]}",
    );
    // A line is never closed.
    check(
        r#"{"type":"LineString","coordinates":[[0,0],[1,0],[1,1]]}"#,
        COERCE,
        "LINE[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN)]",
    );
    // `left` fills the ring from its end.
    let closed = r#"[[[0,0],[1,0],[1,1],[0,0]]]"#;
    check(
        &format!(r#"{{"type":"Polygon","orientation":"cw","coordinates":{closed}}}"#),
        DEFAULT,
        "POLYGON{[(0.0 0.0 NaN),(1.0 1.0 NaN),(1.0 0.0 NaN),(0.0 0.0 NaN)]}",
    );
    let left = Options {
        right_orientation: false,
        ..DEFAULT
    };
    check(
        &format!(r#"{{"type":"Polygon","coordinates":{closed}}}"#),
        left,
        "POLYGON{[(0.0 0.0 NaN),(1.0 1.0 NaN),(1.0 0.0 NaN),(0.0 0.0 NaN)]}",
    );
    // The document's orientation wins over the mapping's.
    check(
        &format!(r#"{{"type":"Polygon","orientation":"RIGHT","coordinates":{closed}}}"#),
        left,
        "POLYGON{[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]}",
    );
    // `asLineComponents` with `left` and `coerce` on an open ring fills from
    // the last slot down to 1, so slot 0 stays 0.0 and the closing copy of it
    // is 0.0 too: Java's ring starts and ends at (0, 0).
    check(
        r#"{"type":"Polygon","orientation":"left","coordinates":[[[1,1],[2,1],[2,2]]]}"#,
        COERCE,
        "POLYGON{[(0.0 0.0 NaN),(2.0 2.0 NaN),(2.0 1.0 NaN),(0.0 0.0 NaN)]}",
    );
    check(
        &format!(r#"{{"type":"Polygon","orientation":"up","coordinates":{closed}}}"#),
        DEFAULT,
        &format!("{BUILD}\nillegal_argument_exception: Unknown orientation [up]"),
    );
}

#[test]
fn z_values_follow_ignore_z_value() {
    let strict = Options {
        ignore_z: false,
        ..DEFAULT
    };
    check(
        r#"{"type":"Point","coordinates":[1,2,3]}"#,
        strict,
        "illegal_argument_exception: found Z value [3.0] but [ignore_z_value] parameter is [false]",
    );
    check(
        r#"{"type":"Point","coordinates":[1,2]}"#,
        strict,
        "POINT(1.0 2.0 NaN)",
    );
    check(
        r#"{"type":"LineString","coordinates":[[1,2,5],[3,4,6]]}"#,
        DEFAULT,
        "LINE[(1.0 2.0 5.0),(3.0 4.0 6.0)]",
    );
}

#[test]
fn malformed_coordinates_fail_as_parse_coordinates_fails() {
    let cases = [
        (
            r#"[[1,2],[3,4,5]]"#,
            "parse_exception: Exception parsing coordinates: number of dimensions do not match",
        ),
        (
            r#"[[1,2],[null,4]]"#,
            "illegal_argument_exception: coordinates cannot contain NULL values)",
        ),
        (
            r#"[[1,null],[3,4]]"#,
            "parse_exception: geo coordinates must be numbers",
        ),
        (
            r#"[["1",2],[3,4]]"#,
            "parse_exception: geo coordinates must be numbers",
        ),
        (
            r#"[[1,2,3,4],[3,4]]"#,
            "parse_exception: geo coordinates greater than 3 dimensions are not supported",
        ),
        (
            r#"[[],[3,4]]"#,
            "exception: attempting to get number of dimensions on an empty coordinate node",
        ),
    ];
    for (coordinates, cause) in cases {
        check(
            &format!(r#"{{"type":"LineString","coordinates":{coordinates}}}"#),
            DEFAULT,
            &format!("{COORDS}\n{cause}"),
        );
    }
}

#[test]
fn coordinates_are_read_from_jackson_s_token_stream() {
    // An object's own tokens are read like any other non-number: `{}` ends
    // the point before it, then its end leaves an empty node.
    check(
        r#"{"type":"MultiPoint","coordinates":[[1,2,{}]]}"#,
        DEFAULT,
        &format!(
            "{COORDS}\nexception: attempting to get number of dimensions on an empty coordinate node"
        ),
    );
    check(
        r#"{"type":"MultiPoint","coordinates":[[1,2,{"a":1}],[3,4]]}"#,
        DEFAULT,
        &format!("{COORDS}\nparse_exception: geo coordinates must be numbers"),
    );
    // `parseSub` checks the end after `parseValue`'s catch, so this failure
    // is not wrapped.
    check(
        r#"{"type":"Point","coordinates":[1,2,"x"]}"#,
        DEFAULT,
        "illegal_state_exception: parser for [coordinates] did not end on END_ARRAY",
    );
    // Stopped at the inner array's end, the parser leaves the rest to
    // `ObjectParser`, which reads it as values of no field and skips them.
    check(
        r#"{"type":"MultiPoint","coordinates":[[1,2,"x"],[3,4]]}"#,
        DEFAULT,
        "MULTIPOINT<POINT(1.0 2.0 NaN)>",
    );
    // Jackson reads the integer `-0` as an integer: 0.0, not -0.0.
    check(
        r#"{"type":"Point","coordinates":[-0,-0.0]}"#,
        DEFAULT,
        "POINT(0.0 -0.0 NaN)",
    );
    check(
        r#"{"type":"Polygon","coordinates":[[[-0,0],[1,0],[1,1],[0,0]]]}"#,
        COERCE,
        "POLYGON{[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]}",
    );
    // `Double.parseDouble` takes a hexadecimal number, and trims what it names.
    check(
        r#"{"type":"circle","coordinates":[1,2],"radius":"0x1p3km"}"#,
        DEFAULT,
        "CIRCLE(1.0 2.0 NaN)8000.0",
    );
    check(
        r#"{"type":"circle","coordinates":[1,2],"radius":" 5x"}"#,
        DEFAULT,
        "x_content_parse_exception: [geojson] failed to parse field [radius]\nnumber_format_exception: For input string: \"5x\"",
    );
}
