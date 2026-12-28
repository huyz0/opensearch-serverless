//! docs/specs/field-geo-shape AC-7: legacy GeoJSON shapes built as `Json`
//! values, for what no JSON text this node accepts can say: a repeated key,
//! and nesting deeper than the JSON reader allows.

use crate::geometry_common;

use geometry_common::legacy_value;
use oss_doc::mapping::json::Json;

const PT: &str = "POINT(1.0 2.0 NaN)";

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
