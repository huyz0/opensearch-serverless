//! docs/specs/field-geo-shape AC-1: the GeoJSON refusals, each with the
//! Java's exception type, message and cause chain, read off `GeoJson.java`,
//! `ObjectParser.java` and `ConstructingObjectParser.java` as
//! `geometry_geojson.rs`'s expectations are.

use crate::geometry_common;

use geometry_common::{BUILD, DEFAULT, check};

#[test]
fn a_shape_of_the_wrong_depth_is_refused() {
    let cases = [
        (
            r#""Point","coordinates":[[1,2]]"#,
            "exception: expected a single points but got a list",
        ),
        (
            r#""MultiPoint","coordinates":[1,2]"#,
            "exception: expected a list of points but got a point",
        ),
        (
            r#""LineString","coordinates":[[1,2]]"#,
            "exception: not enough points to build a line",
        ),
        (
            r#""Polygon","coordinates":[[1,2],[3,4]]"#,
            "exception: expected a list of points but got a point",
        ),
        (
            r#""Polygon","coordinates":[]"#,
            "index_out_of_bounds_exception: Index 0 out of bounds for length 0",
        ),
        (
            r#""Polygon","coordinates":[[[0,0],[1,0],[0,0]]]"#,
            "illegal_argument_exception: at least 4 polygon points required",
        ),
        (
            r#""envelope","coordinates":[[1,2]]"#,
            "parse_exception: invalid number of points [1] provided for geo_shape [ENVELOPE] when expecting an array of 2 coordinates",
        ),
        // `asRectangle` reads `children` and each corner's `coordinate`
        // unchecked; the messages are helpful-NPE text, see the spec.
        (
            r#""envelope","coordinates":[1,2]"#,
            "null_pointer_exception: Cannot invoke \"java.util.List.size()\" because \"this.children\" is null",
        ),
        (
            r#""envelope","coordinates":[[[0,1]],[1,2]]"#,
            "null_pointer_exception: Cannot invoke \"org.opensearch.geometry.Point.getX()\" because \"uL\" is null",
        ),
        (
            r#""envelope","coordinates":[[1,2],[[0,1]]]"#,
            "null_pointer_exception: Cannot invoke \"org.opensearch.geometry.Point.getX()\" because \"lR\" is null",
        ),
        (
            r#""envelope","coordinates":[[0,1],[10,5]]"#,
            "illegal_argument_exception: max y cannot be less than min x",
        ),
        (
            r#""circle","coordinates":[1,2],"radius":"-1m""#,
            "illegal_argument_exception: Circle radius [-1.0] cannot be negative",
        ),
        (
            r#""circle","coordinates":[1,2]"#,
            "parse_exception: radius is not specified",
        ),
        (r#""Point""#, "parse_exception: coordinates not included"),
        (
            r#""GeometryCollection""#,
            "parse_exception: geometries not included",
        ),
        (
            r#""GeometryCollection","geometries":[],"coordinates":[1,2]"#,
            "parse_exception: parameter coordinates is not supported for type GeometryCollection",
        ),
        (
            r#""GeometryCollection","geometries":[]"#,
            "illegal_argument_exception: the list of shapes cannot be null or empty",
        ),
        (
            r#""Point","coordinates":[1,2],"radius":"1m""#,
            "parse_exception: parameter radius is not supported for type Point",
        ),
        (
            r#""Point","coordinates":[1,2],"orientation":"left""#,
            "parse_exception: parameter orientation is not supported for type Point",
        ),
        (
            r#""Polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]]],"geometries":[]"#,
            "parse_exception: parameter geometries is not supported for type Polygon",
        ),
        (
            r#""LinearRing","coordinates":[[0,0],[1,0],[1,1],[0,0]]"#,
            "parse_exception: unsupported shape type LinearRing",
        ),
        (
            r#""Triangle","coordinates":[1,2]"#,
            "illegal_argument_exception: No enum constant org.opensearch.geometry.ShapeType.TRIANGLE",
        ),
    ];
    for (members, cause) in cases {
        check(
            &format!("{{\"type\":{members}}}"),
            DEFAULT,
            &format!("{BUILD}\n{cause}"),
        );
    }
}

#[test]
fn values_of_the_wrong_kind_are_refused_by_the_object_parser() {
    check(
        r#"{"coordinates":[1,2]}"#,
        DEFAULT,
        "illegal_argument_exception: Required [type]",
    );
    for (members, cause) in [
        (
            r#""type":null"#,
            "x_content_parse_exception: [geojson] type doesn't support values of type: VALUE_NULL",
        ),
        (
            r#""type":["Point"]"#,
            "x_content_parse_exception: [geojson] type doesn't support values of type: START_ARRAY",
        ),
        (
            r#""type":"circle","coordinates":[1,2],"radius":"km""#,
            "x_content_parse_exception: [geojson] failed to parse field [radius]\nnumber_format_exception: empty String",
        ),
        (
            r#""type":1"#,
            "x_content_parse_exception: [geojson] type doesn't support values of type: VALUE_NUMBER",
        ),
        (
            r#""type":"Point","coordinates":{"x":1}"#,
            "x_content_parse_exception: [geojson] coordinates doesn't support values of type: START_OBJECT",
        ),
        // `VALUE_ARRAY` takes a scalar, and `parseCoordinates` reads the token
        // after it, which is never a number.
        (
            r#""type":"Point","coordinates":"1,2""#,
            "x_content_parse_exception: [geojson] failed to parse field [coordinates]\nparse_exception: geo coordinates must be numbers",
        ),
        (
            r#""type":"Point","coordinates":null,"x":1"#,
            "x_content_parse_exception: [geojson] failed to parse field [coordinates]\nparse_exception: geo coordinates must be numbers",
        ),
        (
            r#""type":"Point","coordinates":[1,2],"orientation":true"#,
            "x_content_parse_exception: [geojson] orientation doesn't support values of type: VALUE_BOOLEAN",
        ),
        (
            r#""type":"circle","coordinates":[1,2],"radius":5"#,
            "x_content_parse_exception: [geojson] radius doesn't support values of type: VALUE_NUMBER",
        ),
        (
            r#""type":"GeometryCollection","geometries":"x""#,
            "x_content_parse_exception: [geojson] geometries doesn't support values of type: VALUE_STRING",
        ),
        (
            r#""type":"circle","coordinates":[1,2],"radius":"5parsecs""#,
            "x_content_parse_exception: [geojson] failed to parse field [radius]\nnumber_format_exception: For input string: \"5parsecs\"",
        ),
    ] {
        check(&format!("{{{members}}}"), DEFAULT, cause);
    }
}

#[test]
fn a_collection_member_fails_inside_its_field() {
    // `parseArray` reads each member with `PARSER`; an array is no value.
    check(
        r#"{"type":"GeometryCollection","geometries":[[1]]}"#,
        DEFAULT,
        "x_content_parse_exception: [geojson] failed to parse field [geometries]\nillegal_state_exception: expected value but got [START_ARRAY]",
    );
    // A member's own failure is wrapped by the field.
    check(
        r#"{"type":"GeometryCollection","geometries":[{"type":"Point"}]}"#,
        DEFAULT,
        &format!(
            "x_content_parse_exception: [geojson] failed to parse field [geometries]\n{BUILD}\nparse_exception: coordinates not included"
        ),
    );
    // `ObjectParser.parse` off an object reads past one token, so a scalar
    // before an object is passed over; one with no object after it fails.
    check(
        r#"{"type":"GeometryCollection","geometries":[1,{"type":"Point","coordinates":[1,2]}]}"#,
        DEFAULT,
        "COLLECTION<POINT(1.0 2.0 NaN)>",
    );
    check(
        r#"{"type":"GeometryCollection","geometries":[1]}"#,
        DEFAULT,
        "x_content_parse_exception: [geojson] failed to parse field [geometries]\nx_content_parse_exception: [geojson] Expected START_OBJECT but was: END_ARRAY",
    );
    check(
        r#"{"type":"GeometryCollection","geometries":[{"type":"Point","coordinates":[1,2]},{"type":"Point","coordinates":[1,2,3]}]}"#,
        DEFAULT,
        &format!(
            "{BUILD}\nillegal_argument_exception: all elements of the collection should have the same number of dimension"
        ),
    );
}

#[test]
fn the_last_constructor_argument_builds_the_geometry_at_once() {
    // With all five arguments in, `buildTarget` runs inside the last field's
    // parse, so its failure is wrapped by that field too, and fields after it
    // are not read.
    check(
        r#"{"type":"Point","coordinates":[1,2],"geometries":[],"orientation":"left","radius":"1m","type2":1}"#,
        DEFAULT,
        &format!(
            "x_content_parse_exception: [geojson] failed to parse field [radius]\n{BUILD}\nparse_exception: parameter geometries is not supported for type Point"
        ),
    );
}
