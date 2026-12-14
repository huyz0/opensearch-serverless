//! `copy_to` copies a value into the fields it names, as the stock recording
//! in `fixtures/compat/geo/point-options.json` shows for a `geo_point`.

use oss_doc::document::{self, FieldValue};
use oss_doc::mapping::{Mapping, ParseOptions};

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

fn fields(mapping: &str, source: &str) -> Result<Vec<String>, String> {
    let mapping = Mapping::parse_with(mapping.as_bytes(), ON).expect("maps");
    let parsed = document::parse(&mapping, "1", source.as_bytes()).map_err(|e| e.to_string())?;
    Ok(parsed
        .fields
        .iter()
        .map(|(name, v)| match v {
            FieldValue::GeoPoint { lat, lon } => format!("{name}={lat},{lon}"),
            other => format!("{name}={other:?}"),
        })
        .collect())
}

#[test]
fn a_geo_point_is_indexed_in_itself_and_in_each_target() {
    let mapping = r#"{"properties":{"all":{"type":"geo_point"},"location":{"type":"geo_point","copy_to":"all"}}}"#;
    for value in [r#"{"lat":1,"lon":2}"#, r#""1,2""#, "[2,1]"] {
        let got = fields(mapping, &format!(r#"{{"location":{value}}}"#)).expect("indexed");
        assert_eq!(got, ["location=1,2", "all=1,2"], "{value}");
    }
}

#[test]
fn a_scalar_is_copied_into_a_field_of_its_own_type() {
    let mapping = r#"{"properties":{"a":{"type":"keyword","copy_to":["b","c"]},"b":{"type":"keyword"},"c":{"type":"keyword"}}}"#;
    let got = fields(mapping, r#"{"a":"x"}"#).expect("indexed");
    assert_eq!(got.len(), 3, "{got:?}");
    assert!(
        got[1].starts_with("b=") && got[2].starts_with("c="),
        "{got:?}"
    );
}

#[test]
fn a_target_the_mapping_lacks_is_refused_as_unsupported() {
    let mapping = r#"{"properties":{"a":{"type":"keyword","copy_to":"nope"}}}"#;
    let mapping = Mapping::parse_with(mapping.as_bytes(), ON).expect("maps");
    let err = document::parse(&mapping, "1", br#"{"a":"x"}"#).expect_err("refused");
    assert!(err.is_unsupported(), "{err:?}");
}

#[test]
fn a_vector_field_is_not_a_copy_target() {
    let mapping = r#"{"properties":{"a":{"type":"keyword","copy_to":"v"},"v":{"type":"knn_vector","dimension":2,"method":{"name":"hnsw","engine":"lucene"}}}}"#;
    let options = ParseOptions {
        knn: Some(true),
        ..ON
    };
    let mapping = Mapping::parse_with(mapping.as_bytes(), options).expect("maps");
    let err = document::parse(&mapping, "1", br#"{"a":"x"}"#).expect_err("refused");
    assert!(err.is_unsupported(), "{err:?}");
    assert!(format!("{err:?}").contains("[copy_to]"), "{err:?}");
}
