use super::*;

fn upload(data: &str) -> String {
    format!(r#"{{"index":"places","field":"loc","type":"geo_point","data":{data}}}"#)
}

fn feature(geometry: &str, properties: &str) -> String {
    format!(r#"{{"type":"Feature","geometry":{geometry},"properties":{properties}}}"#)
}

const POINT: &str = r#"{"type":"Point","coordinates":[-71.5,41.25]}"#;

#[test]
fn a_point_becomes_a_document_with_its_properties_and_a_bulk_action() {
    let data = format!(
        r#"{{"type":"FeatureCollection","features":[{}]}}"#,
        feature(POINT, r#"{"name":"a"}"#)
    );
    let plan = read(upload(&data).as_bytes()).expect("read");
    assert_eq!(plan.index, "places");
    assert_eq!(plan.field, "loc");
    assert_eq!(plan.positions, vec![0]);
    assert!(plan.failures.is_empty());
    assert_eq!(
        String::from_utf8(plan.body).expect("utf8"),
        "{\"index\":{\"_index\":\"places\"}}\n{\"loc\":{\"lat\":41.25,\"lon\":-71.5},\"name\":\"a\"}\n"
    );
}

#[test]
fn a_bare_array_of_features_is_read_and_a_null_properties_is_empty() {
    let data = format!("[{}]", feature(POINT, "null"));
    let plan = read(upload(&data).as_bytes()).expect("read");
    assert_eq!(plan.positions, vec![0]);
    let missing = r#"[{"geometry":{"type":"Point","coordinates":[1,2]}}]"#;
    assert_eq!(
        read(upload(missing).as_bytes()).expect("read").positions,
        vec![0]
    );
}

#[test]
fn a_feature_that_does_not_parse_is_named_by_its_position_and_the_rest_go_on() {
    let features = [
        feature(POINT, "{}"),
        "5".to_owned(),
        r#"{"type":"Feature"}"#.to_owned(),
        feature(r#"{"type":"Polygon","coordinates":[]}"#, "{}"),
        feature(r#"{"type":"Point","coordinates":[1]}"#, "{}"),
        feature(r#"{"type":"Point","coordinates":["a",2]}"#, "{}"),
        feature(POINT, "7"),
        feature(POINT, "{}"),
    ];
    let data = format!("[{}]", features.join(","));
    let plan = read(upload(&data).as_bytes()).expect("read");
    assert_eq!(plan.positions, vec![0, 7]);
    let got: Vec<(usize, &str)> = plan
        .failures
        .iter()
        .map(|f| (f.index, f.reason.as_str()))
        .collect();
    assert_eq!(
        got,
        vec![
            (1, "the feature is not an object"),
            (2, "the feature has no geometry"),
            (3, "only a Point geometry is served for a geo_point"),
            (4, "the Point has no [lon, lat] coordinates"),
            (5, "the Point's coordinates are not numbers"),
            (6, "the feature's properties are not an object"),
        ]
    );
}

#[test]
fn the_request_must_name_what_it_needs() {
    let cases = [
        ("not json", "the request body is not JSON"),
        (
            r#"{"field":"f","type":"geo_point","data":[]}"#,
            "[index] is required",
        ),
        (
            r#"{"index":"","field":"f","type":"geo_point","data":[]}"#,
            "[index] is required",
        ),
        (
            r#"{"index":"i","type":"geo_point","data":[]}"#,
            "[field] is required",
        ),
        (
            r#"{"index":"i","field":"f","type":"geo_shape","data":[]}"#,
            "[type] must be [geo_point]",
        ),
        (
            r#"{"index":"i","field":"f","type":"geo_point"}"#,
            "[data] is required",
        ),
        (
            r#"{"index":"i","field":"f","type":"geo_point","data":{}}"#,
            "[data] must hold a [features] array",
        ),
        (
            r#"{"index":"i","field":"f","type":"geo_point","data":{"features":3}}"#,
            "[data] must hold a [features] array",
        ),
    ];
    for (body, reason) in cases {
        assert_eq!(
            read(body.as_bytes()).unwrap_err(),
            Refused::Invalid(reason.into()),
            "{body}"
        );
    }
}

#[test]
fn the_most_features_are_taken_and_one_more_is_refused() {
    let at = |n: usize| upload(&format!("[{}]", vec![feature(POINT, "{}"); n].join(",")));
    let plan = read(at(MAX_FEATURES).as_bytes()).expect("the most");
    assert_eq!(plan.positions.len(), MAX_FEATURES);
    assert_eq!(
        read(at(MAX_FEATURES + 1).as_bytes()).unwrap_err(),
        Refused::TooMany
    );
}
