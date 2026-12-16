//! docs/specs/field-geo-shape AC-5: `geo_shape` in a mapping, as
//! `GeoShapeFieldMapper`, `AbstractShapeGeometryFieldMapper`,
//! `AbstractGeometryFieldMapper` and `TypeParsers.parseField` at 3.10.0
//! read, merge and write it.

use oss_doc::mapping::{Mapping, MappingError, ParseOptions};

const ON: ParseOptions = ParseOptions {
    faiss_hnsw: false,
    knn: None,
    knn_models: false,
    nested: false,
    geo: true,
    percolator: false,
    wildcard: false,
    custom_analyzers: false,
};

fn mapping(params: &str) -> Result<Mapping, MappingError> {
    let json = format!(r#"{{"properties":{{"s":{{"type":"geo_shape"{params}}}}}}}"#);
    Mapping::parse_with(json.as_bytes(), ON)
}

fn written(params: &str) -> String {
    mapping(params).expect(params).to_json()
}

/// The error and its causes, as (type, reason) pairs.
fn chain(e: &MappingError) -> Vec<(&'static str, String)> {
    let mut out = vec![(e.ty, e.reason.clone())];
    let mut at = e;
    while let Some(c) = &at.caused_by {
        out.push((c.ty, c.reason.clone()));
        at = c;
    }
    out
}

#[test]
fn a_geo_shape_maps_only_where_the_node_indexes_geo_fields() {
    let json = r#"{"properties":{"s":{"type":"geo_shape"}}}"#;
    let e = Mapping::parse(json.as_bytes()).expect_err("unsupported");
    assert!(e.is_unsupported(), "{e:?}");
    assert!(
        e.reason.contains("field type [geo_shape] on field [s]"),
        "{e:?}"
    );
    assert_eq!(written(""), json);
}

#[test]
fn orientation_is_read_by_name_and_written_as_the_enum() {
    for (given, want) in [
        ("right", "RIGHT"),
        ("ccw", "RIGHT"),
        ("CounterClockwise", "RIGHT"),
        ("left", "LEFT"),
        ("CW", "LEFT"),
        ("clockwise", "LEFT"),
    ] {
        assert_eq!(
            written(&format!(r#","orientation":"{given}""#)),
            format!(r#"{{"properties":{{"s":{{"type":"geo_shape","orientation":"{want}"}}}}}}"#),
            "{given}"
        );
    }
    let e = mapping(r#","orientation":"Up""#).expect_err("refused");
    assert_eq!(
        chain(&e).last().cloned(),
        Some((
            "illegal_argument_exception",
            "Unknown orientation [up]".to_owned()
        ))
    );
    // `fieldNode.toString()` of a number.
    let e = mapping(r#","orientation":1"#).expect_err("refused");
    assert!(e.to_string().contains("Unknown orientation [1]"), "{e}");
    let e = mapping(r#","orientation":null"#).expect_err("refused");
    assert!(
        chain(&e)
            .iter()
            .any(|(t, _)| *t == "null_pointer_exception"),
        "{e:?}"
    );
}

#[test]
fn parameters_are_written_back_in_the_java_s_order() {
    // An explicit flag is written even at its default; `index` never is.
    assert_eq!(
        written(
            r#","coerce":false,"orientation":"left","meta":{"a":"b"},"ignore_z_value":true,"ignore_malformed":"true","index":false,"store":true,"doc_values":false,"copy_to":"t","fields":{"k":{"type":"keyword"}}"#
        )
        .replace(r#","t":{"type":"keyword"}"#, ""),
        r#"{"properties":{"s":{"type":"geo_shape","doc_values":false,"store":true,"fields":{"k":{"type":"keyword"}},"copy_to":["t"],"meta":{"a":"b"},"ignore_malformed":true,"ignore_z_value":true,"coerce":false,"orientation":"LEFT"}}}"#
    );
}

#[test]
fn parameters_are_taken_in_the_parsers_pass_order() {
    // `orientation` is read in the first pass, before `store`'s bad value.
    let e = mapping(r#","store":"maybe","orientation":"up""#).expect_err("refused");
    assert!(e.to_string().contains("Unknown orientation [up]"), "{e}");
    // The flags in the second, before `parseField`'s.
    let e = mapping(r#","store":"maybe","ignore_z_value":"maybe""#).expect_err("refused");
    assert!(
        e.to_string()
            .contains("Could not convert [s.ignore_z_value] to boolean"),
        "{e}"
    );
    let e = mapping(r#","coerce":"maybe""#).expect_err("refused");
    assert!(
        e.to_string()
            .contains("Could not convert [s.coerce] to boolean"),
        "{e}"
    );
    // What no pass takes is named together, in the mapping's order.
    let e = mapping(r#","foo":1,"orientation":"left","bar":true"#).expect_err("refused");
    assert_eq!(
        chain(&e).last().cloned(),
        Some((
            "mapper_parsing_exception",
            "Mapping definition for [s] has unsupported parameters:  [foo : 1] [bar : true]"
                .to_owned()
        ))
    );
}

#[test]
fn a_legacy_prefix_tree_parameter_is_refused_as_unsupported() {
    for p in [
        r#","tree":"quadtree""#,
        r#","strategy":"recursive""#,
        r#","tree_levels":6"#,
        r#","precision":"1km""#,
        r#","distance_error_pct":0.1"#,
        r#","points_only":true"#,
    ] {
        let e = mapping(p).expect_err(p);
        assert!(e.is_unsupported(), "{p}: {e:?}");
    }
}

#[test]
fn an_update_merges_a_geo_shape_as_the_geometry_mapper_does() {
    let parse = |p: &str| mapping(p).expect("maps");
    let mut m = parse("");
    for p in [
        r#","orientation":"left""#,
        r#","coerce":true"#,
        r#","ignore_malformed":true"#,
        r#","ignore_z_value":false"#,
    ] {
        m = m.merge(&parse(p)).expect("merges");
    }
    assert_eq!(
        m.to_json(),
        r#"{"properties":{"s":{"type":"geo_shape","ignore_malformed":true,"ignore_z_value":false,"coerce":true,"orientation":"LEFT"}}}"#
    );
    let head = "Mapper for [s] conflicts with existing mapping:\n[";
    let e = parse("")
        .merge(&parse(r#","doc_values":false"#))
        .expect_err("fixed");
    assert_eq!(
        e.reason,
        format!("{head}mapper [s] has different [doc_values] values]")
    );
    let e = parse("")
        .merge(&parse(r#","store":true"#))
        .expect_err("fixed");
    assert_eq!(
        e.reason,
        format!("{head}mapper [s] has different [store] values]")
    );
}

#[test]
fn a_null_parameter_is_refused_as_parse_field_refuses_it() {
    for key in ["copy_to", "foo", "store", "fields", "meta"] {
        let e = mapping(&format!(r#","{key}":null"#)).expect_err(key);
        assert_eq!(
            chain(&e).last().cloned(),
            Some((
                "mapper_parsing_exception",
                format!("[{key}] must not have a [null] value")
            )),
            "{key}"
        );
    }
}
