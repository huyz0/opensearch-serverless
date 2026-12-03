//! docs/specs/field-geo-shape AC-7: a query's inline GeoJSON shape read as
//! `ShapeParser.parse` reads it (`GeoJsonParser`, `GeoShapeType`,
//! `CoordinateNode`), then built as each builder's `buildGeometry` builds
//! it. Expectations are read off those files; the builders need JTS and
//! spatial4j, which cannot be fetched to run them.

mod geometry_common;

use geometry_common::{legacy, legacy_value};
use oss_doc::mapping::json::Json;

#[track_caller]
fn check(cases: &[(&str, &str)]) {
    for (text, want) in cases {
        assert_eq!(legacy(text), *want, "for {text}");
    }
}

const PT: &str = "POINT(1.0 2.0 NaN)";

#[test]
fn each_shape_type_builds_its_geometry_without_altitude() {
    check(&[
        (r#"{"type":"Point","coordinates":[1,2]}"#, PT),
        (r#"{"coordinates":[1,2,3],"type":"POINT"}"#, PT),
        (
            r#"{"type":"multipoint","coordinates":[[1,2],[3,4,5]]}"#,
            "parse_exception: Exception parsing coordinates: number of dimensions do not match",
        ),
        (
            r#"{"type":"multipoint","coordinates":[[1,2,7],[3,4,5]]}"#,
            "MULTIPOINT<POINT(1.0 2.0 NaN);POINT(3.0 4.0 NaN)>",
        ),
        (
            r#"{"type":"linestring","coordinates":[[0,0],[1,1]]}"#,
            "LINE[(0.0 0.0 NaN),(1.0 1.0 NaN)]",
        ),
        (
            r#"{"type":"multilinestring","coordinates":[[[0,0],[1,1]],[[2,2],[3,3]]]}"#,
            "MULTILINE<LINE[(0.0 0.0 NaN),(1.0 1.0 NaN)];LINE[(2.0 2.0 NaN),(3.0 3.0 NaN)]>",
        ),
        // Rings are kept as written: the orientation reaches no builder's
        // `buildGeometry`.
        (
            r#"{"type":"polygon","orientation":"cw","coordinates":[[[0,0],[0,10],[10,10],[0,0]],[[1,1],[2,1],[2,2],[1,1]]]}"#,
            "POLYGON{[(0.0 0.0 NaN),(0.0 10.0 NaN),(10.0 10.0 NaN),(0.0 0.0 NaN)]|[(1.0 1.0 NaN),(2.0 1.0 NaN),(2.0 2.0 NaN),(1.0 1.0 NaN)]}",
        ),
        (
            r#"{"type":"multipolygon","coordinates":[[[[0,0],[1,0],[1,1],[0,0]]]]}"#,
            "MULTIPOLYGON<POLYGON{[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]}>",
        ),
        (
            r#"{"type":"multipolygon","coordinates":[]}"#,
            "MULTIPOLYGON<>",
        ),
        (
            r#"{"type":"envelope","coordinates":[[-10,10],[10,-10]]}"#,
            "BBOX(-10.0 10.0 10.0 -10.0 NaN NaN)",
        ),
        (
            r#"{"type":"BBOX","coordinates":[[-10,10],[10,-10]]}"#,
            "BBOX(-10.0 10.0 10.0 -10.0 NaN NaN)",
        ),
        (
            r#"{"type":"circle","coordinates":[1,2],"radius":"1km"}"#,
            "CIRCLE(1.0 2.0 NaN)1000.0",
        ),
        (
            r#"{"radius":5,"coordinates":[1,2,3]}"#,
            "CIRCLE(1.0 2.0 NaN)5.0",
        ),
        (
            r#"{"type":"geometrycollection","geometries":[{"type":"point","coordinates":[1,2]},"LINESTRING (0 0, 1 1)"]}"#,
            "COLLECTION<POINT(1.0 2.0 NaN);LINE[(0.0 0.0 NaN),(1.0 1.0 NaN)]>",
        ),
        (r#"{"geometries":[]}"#, "COLLECTION<>"),
        ("null", "null"),
        // Jackson reads an integer `-0` as `0.0`.
        (
            r#"{"type":"point","coordinates":[-0,-0.0]}"#,
            "POINT(0.0 -0.0 NaN)",
        ),
    ]);
}

#[test]
fn fields_are_read_in_any_order_and_unknown_ones_skipped() {
    check(&[
        (
            r#"{"foo":{"type":"polygon","coordinates":[]},"type":"point","bar":[1,[2]],"baz":7,"coordinates":[1,2]}"#,
            PT,
        ),
        (
            r#"{"type":"polygon","orientation":"LEFT","coordinates":[[[0,0],[1,0],[1,1],[0,0]]]}"#,
            "POLYGON{[(0.0 0.0 NaN),(1.0 0.0 NaN),(1.0 1.0 NaN),(0.0 0.0 NaN)]}",
        ),
    ]);
}

#[test]
fn coordinates_are_read_from_jackson_s_token_stream() {
    check(&[
        // A third member that is not a number ends the point there; the rest
        // of the array reaches the field loop, whose next object's end ends
        // the shape, so `orientation` is never read.
        (
            r#"{"type":"point","coordinates":[1,2,"x",{}],"orientation":"bad"}"#,
            PT,
        ),
        // The rest of the array is skipped token by token, and the fields
        // after it are read.
        (
            r#"{"type":"point","coordinates":[1,2,"x",5,[6]],"orientation":"right"}"#,
            "parse_exception: cannot have [orientation] with type set to [point]",
        ),
        // The inner array's end ends the outer list too: `[3,4]` is skipped.
        (
            r#"{"type":"multipoint","coordinates":[[1,2,"x"],[3,4]]}"#,
            "MULTIPOINT<POINT(1.0 2.0 NaN)>",
        ),
        (
            r#"{"type":"point","coordinates":{"a":1}}"#,
            "parse_exception: coordinates cannot be specified as objects",
        ),
        (
            r#"{"type":"multipoint","coordinates":[[1,2],{}]}"#,
            "parse_exception: coordinates cannot be specified as objects",
        ),
        (
            r#"{"type":"point","coordinates":[null]}"#,
            "illegal_argument_exception: coordinates cannot contain NULL values)",
        ),
        (
            r#"{"type":"point","coordinates":[1,null]}"#,
            "parse_exception: geo coordinates must be numbers",
        ),
        (
            r#"{"type":"point","coordinates":"1,2"}"#,
            "parse_exception: geo coordinates must be numbers",
        ),
        (
            r#"{"type":"point","coordinates":["1",2]}"#,
            "parse_exception: geo coordinates must be numbers",
        ),
        (
            r#"{"type":"point","coordinates":[1,2,3,4]}"#,
            "parse_exception: geo coordinates greater than 3 dimensions are not supported",
        ),
        (
            r#"{"type":"multipoint","coordinates":[[1,2],[]]}"#,
            "exception: attempting to get number of dimensions on an empty coordinate node",
        ),
    ]);
}

#[test]
fn the_object_s_checks_come_in_the_java_s_order() {
    check(&[
        (
            r#"{"coordinates":[1,2]}"#,
            "parse_exception: shape type not included",
        ),
        (
            r#"{"type":"point"}"#,
            "parse_exception: coordinates not included",
        ),
        (
            r#"{"type":"geometrycollection","coordinates":[1,2]}"#,
            "parse_exception: geometries not included",
        ),
        (
            r#"{"type":"triangle","coordinates":[1,2]}"#,
            "illegal_argument_exception: unknown geo_shape [triangle]",
        ),
        (
            r#"{"type":"point","geometries":[],"coordinates":[1,2]}"#,
            "parse_exception: cannot have [geometries] with type set to [point]",
        ),
        (
            r#"{"type":"point","radius":"1m","coordinates":[1,2]}"#,
            "parse_exception: cannot have [radius] with type set to [point]",
        ),
        (
            r#"{"type":"point","orientation":"right","coordinates":[1,2]}"#,
            "parse_exception: cannot have [orientation] with type set to [point]",
        ),
        (
            r#"{"radius":"1m","type":"point","coordinates":[1,2]}"#,
            "parse_exception: type already parsed as [circle] cannot redefine as [point]",
        ),
        // Before the type is known, `orientation` is taken by any shape.
        (
            r#"{"orientation":"cw","type":"point","coordinates":[1,2]}"#,
            PT,
        ),
        (
            r#"{"geometries":[],"type":"point"}"#,
            "parse_exception: type already parsed as [geometrycollection] cannot redefine as [point]",
        ),
        (
            r#"{"type":"polygon","orientation":"Up","coordinates":[1,2]}"#,
            "illegal_argument_exception: Unknown orientation [up]",
        ),
        (
            r#"{"type":null,"coordinates":[1,2]}"#,
            "illegal_state_exception: Can't get text on a VALUE_NULL",
        ),
        (
            r#"{"type":["point"],"coordinates":[1,2]}"#,
            "illegal_state_exception: Can't get text on a START_ARRAY",
        ),
        (
            r#"{"type":{"a":1},"coordinates":[1,2]}"#,
            "illegal_state_exception: Can't get text on a START_OBJECT",
        ),
        (
            r#"{"type":true,"coordinates":[1,2]}"#,
            "illegal_argument_exception: unknown geo_shape [true]",
        ),
        (
            r#"{"type":5,"coordinates":[1,2]}"#,
            "illegal_argument_exception: unknown geo_shape [5]",
        ),
        (
            r#"{"type":"polygon","orientation":false,"coordinates":[1,2]}"#,
            "illegal_argument_exception: Unknown orientation [false]",
        ),
        (
            r#"{"radius":"1m","type":"MultiPoint","coordinates":[1,2]}"#,
            "parse_exception: type already parsed as [circle] cannot redefine as [multipoint]",
        ),
        (
            r#"{"type":"circle","coordinates":[1,2],"radius":"abc"}"#,
            "number_format_exception: For input string: \"abc\"",
        ),
        (
            "5",
            "parse_exception: shape must be an object consisting of type and coordinates",
        ),
        (
            "[1,2]",
            "parse_exception: shape must be an object consisting of type and coordinates",
        ),
    ]);
}

#[test]
fn each_type_checks_its_coordinates_as_geo_shape_type_validates() {
    check(&[
        (
            r#"{"type":"point","coordinates":[]}"#,
            "parse_exception: invalid number of points (0) provided when expecting a single coordinate ([lat, lng])",
        ),
        (
            r#"{"type":"point","coordinates":[[1,2]]}"#,
            "parse_exception: multipoint data provided when single point data expected.",
        ),
        (
            r#"{"type":"multipoint","coordinates":[1,2]}"#,
            "parse_exception: single coordinate found when expecting an array of coordinates. change type to point or change data to an array of >0 coordinates",
        ),
        (
            r#"{"type":"multipoint","coordinates":[]}"#,
            "parse_exception: no data provided for multipoint object when expecting >0 points (e.g., [[lat, lng]] or [[lat, lng], ...])",
        ),
        (
            r#"{"type":"multipoint","coordinates":[[1,2],[[3,4]]]}"#,
            "parse_exception: multipoint data provided when single point data expected.",
        ),
        (
            r#"{"type":"linestring","coordinates":[[1,2]]}"#,
            "parse_exception: invalid number of points in LineString (found [1] - must be >= 2)",
        ),
        (
            r#"{"type":"multilinestring","coordinates":[]}"#,
            "parse_exception: invalid number of lines in MultiLineString (found [0] - must be >= 1)",
        ),
        (
            r#"{"type":"multilinestring","coordinates":[[[0,0]]]}"#,
            "parse_exception: invalid number of points in LineString (found [1] - must be >= 2)",
        ),
        (
            r#"{"type":"polygon","coordinates":[]}"#,
            "parse_exception: invalid LinearRing provided for type polygon. Linear ring must be an array of coordinates",
        ),
        (
            r#"{"type":"polygon","coordinates":[[]]}"#,
            "parse_exception: Invalid LinearRing found. No coordinate array provided",
        ),
        (
            r#"{"type":"polygon","coordinates":[[1,2]]}"#,
            "parse_exception: Invalid LinearRing found. Found a single coordinate when expecting a coordinate array",
        ),
        (
            r#"{"type":"polygon","coordinates":[[[0,0],[1,0],[0,0]]]}"#,
            "parse_exception: invalid number of points in LinearRing (found [3] - must be >= [4])",
        ),
        (
            r#"{"type":"polygon","coordinates":[[[0,0],[1,0],[1,1],[0,1]]]}"#,
            "parse_exception: invalid LinearRing found (coordinates are not closed)",
        ),
        // Every ring is checked before any is built.
        (
            r#"{"type":"polygon","coordinates":[[[0,0],[1,0],[1,1],[0,0]],[[0,0],[1,0],[0,0]]]}"#,
            "parse_exception: invalid number of points in LinearRing (found [3] - must be >= [4])",
        ),
        // A last point that is a list is no coordinate, so the ring is open.
        (
            r#"{"type":"polygon","coordinates":[[[0,0],[1,0],[1,1],[[0,0]]]]}"#,
            "parse_exception: invalid LinearRing found (coordinates are not closed)",
        ),
        (
            r#"{"type":"envelope","coordinates":[[1,2]]}"#,
            "parse_exception: invalid number of points [1] provided for geo_shape [envelope] when expecting an array of 2 coordinates",
        ),
        (
            r#"{"type":"geometrycollection","geometries":{}}"#,
            "parse_exception: geometries must be an array of geojson objects",
        ),
        (
            r#"{"type":"geometrycollection","geometries":[5]}"#,
            "parse_exception: shape must be an object consisting of type and coordinates",
        ),
    ]);
}

#[test]
fn build_refusals_follow_every_parse_refusal() {
    check(&[
        (
            r#"{"type":"envelope","coordinates":[[0,1],[10,5]]}"#,
            "illegal_argument_exception: max y cannot be less than min x",
        ),
        (
            r#"{"type":"circle","coordinates":[1,2],"radius":"-1m"}"#,
            "illegal_argument_exception: Circle radius [-1.0] cannot be negative",
        ),
        (
            r#"{"geometries":[{"type":"envelope","coordinates":[[0,1],[10,5]]},{"type":"point","coordinates":[]}]}"#,
            "parse_exception: invalid number of points (0) provided when expecting a single coordinate ([lat, lng])",
        ),
        (
            r#"{"geometries":[{"type":"envelope","coordinates":[[0,1],[10,5]]},{"type":"point","coordinates":[1,2]}]}"#,
            "illegal_argument_exception: max y cannot be less than min x",
        ),
    ]);
}

#[test]
fn where_java_throws_a_null_pointer_exception_the_shape_is_refused() {
    check(&[
        (
            r#"{"type":"circle","coordinates":[1,2]}"#,
            "parse_exception: field [radius] is required for [circle]",
        ),
        (
            r#"{"type":"circle","coordinates":[[1,2]],"radius":"1m"}"#,
            "parse_exception: invalid coordinates for geo_shape [circle]",
        ),
        (
            r#"{"type":"linestring","coordinates":[1,2]}"#,
            "parse_exception: invalid coordinates for geo_shape [linestring]",
        ),
        (
            r#"{"type":"linestring","coordinates":[[1,2],[[3,4]]]}"#,
            "parse_exception: invalid coordinates for geo_shape [linestring]",
        ),
        (
            r#"{"type":"multilinestring","coordinates":[1,2]}"#,
            "parse_exception: invalid coordinates for geo_shape [multilinestring]",
        ),
        (
            r#"{"type":"polygon","coordinates":[[[0,0],[[1,0]],[1,1],[0,0]]]}"#,
            "parse_exception: invalid coordinates for geo_shape [polygon]",
        ),
        (
            r#"{"type":"multilinestring","coordinates":[[[0,0],[[1,0]]]]}"#,
            "parse_exception: invalid coordinates for geo_shape [multilinestring]",
        ),
        (
            r#"{"type":"multipolygon","coordinates":[[[[[0,0]],[1,0],[1,1],[0,0]]]]}"#,
            "parse_exception: invalid coordinates for geo_shape [multipolygon]",
        ),
        (
            r#"{"type":"multipolygon","coordinates":[1,2]}"#,
            "parse_exception: invalid coordinates for geo_shape [multipolygon]",
        ),
        (
            r#"{"type":"polygon","coordinates":[[[[0,0]],[1,0],[1,1],[0,0]]]}"#,
            "parse_exception: invalid coordinates for geo_shape [polygon]",
        ),
        (
            r#"{"type":"envelope","coordinates":[1,2]}"#,
            "parse_exception: invalid coordinates for geo_shape [envelope]",
        ),
        (
            r#"{"type":"envelope","coordinates":[[[1,2]],[[3,4]]]}"#,
            "parse_exception: invalid coordinates for geo_shape [envelope]",
        ),
        (
            r#"{"type":"geometrycollection","geometries":[null]}"#,
            "parse_exception: geo_shape [geometrycollection] cannot have a null or EMPTY member",
        ),
        (
            r#"{"type":"geometrycollection","geometries":["POINT EMPTY"]}"#,
            "parse_exception: geo_shape [geometrycollection] cannot have a null or EMPTY member",
        ),
    ]);
}

/// A point whose coordinates are `arrays` arrays deep.
fn nested(arrays: usize) -> Json {
    let mut value = Json::Arr(vec![Json::Num("1".into()), Json::Num("2".into())]);
    for _ in 1..arrays {
        value = Json::Arr(vec![value]);
    }
    Json::Obj(vec![
        ("type".into(), Json::Str("point".into())),
        ("coordinates".into(), value),
    ])
}

#[test]
fn a_shape_nested_more_than_a_hundred_levels_is_refused() {
    assert_eq!(
        legacy_value(&nested(99)),
        "parse_exception: multipoint data provided when single point data expected."
    );
    assert_eq!(
        legacy_value(&nested(100)),
        "unsupported_mapping: a geo_shape nested more than 100 levels deep"
    );
}

/// An object of the members `members`, which may repeat a key as no JSON
/// text this node accepts does.
fn object(members: &[(&str, Json)]) -> Json {
    Json::Obj(
        members
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    )
}

fn point(coords: &[&str]) -> Json {
    Json::Arr(coords.iter().map(|c| Json::Num((*c).to_owned())).collect())
}

#[test]
fn a_repeated_field_is_read_again() {
    let ty = |t: &str| ("type", Json::Str(t.to_owned()));
    let cases = [
        (
            object(&[
                ty("point"),
                ty("POINT"),
                ("coordinates", point(&["1", "2"])),
            ]),
            PT,
        ),
        (
            object(&[
                ty("point"),
                ty("polygon"),
                ("coordinates", point(&["1", "2"])),
            ]),
            "parse_exception: type already parsed as [point] cannot redefine as [polygon]",
        ),
        (
            object(&[
                ty("point"),
                ("coordinates", point(&["1", "2"])),
                ("coordinates", point(&["3", "4"])),
            ]),
            "POINT(3.0 4.0 NaN)",
        ),
        (
            object(&[
                ty("point"),
                ("coordinates", point(&["1", "2"])),
                ("coordinates", point(&["1", "2", "3"])),
            ]),
            "parse_exception: Exception parsing coordinates: number of dimensions do not match",
        ),
    ];
    for (value, want) in cases {
        assert_eq!(legacy_value(&value), want, "for {value:?}");
    }
}
