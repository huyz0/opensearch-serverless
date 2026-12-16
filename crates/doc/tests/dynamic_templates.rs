//! `dynamic_templates` choose the mapping of the fields a document adds, as
//! the stock recordings in `fixtures/compat/geo/point-options.json` show.

use oss_doc::document;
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

const MAPPING: &str =
    r#"{"dynamic_templates":[{"loc":{"mapping":{"type":"geo_point"},"match":"*_loc"}}]}"#;

fn grown(source: &str) -> Result<String, String> {
    let mapping = Mapping::parse_with(MAPPING.as_bytes(), ON).expect("maps");
    let parsed = document::parse(&mapping, "1", source.as_bytes()).map_err(|e| e.to_string())?;
    Ok(parsed.grown.expect("a field was added").to_json())
}

#[test]
fn a_matching_field_takes_the_templates_mapping_whatever_form_its_value_has() {
    let json =
        grown(r#"{"home_loc":[2,1],"work_loc":"1,2","o_loc":{"lat":1,"lon":2},"other":"x"}"#)
            .expect("indexed");
    assert!(json.starts_with(r#"{"dynamic_templates":[{"loc":{"match":"*_loc","mapping":{"type":"geo_point"}}}],"properties":{"#), "{json}");
    for field in ["home_loc", "work_loc", "o_loc"] {
        assert!(
            json.contains(&format!(r#""{field}":{{"type":"geo_point"}}"#)),
            "{json}"
        );
    }
    assert!(json.contains(r#""other":{"type":"text""#), "{json}");
}

#[test]
fn a_value_the_templates_field_refuses_fails_the_document() {
    let err = grown(r#"{"bad_loc":"oops"}"#).expect_err("refused");
    assert!(
        err.contains("failed to parse field [bad_loc] of type [geo_point]"),
        "{err}"
    );
}

fn types_of(mapping: &str, source: &str) -> String {
    let mapping = Mapping::parse_with(mapping.as_bytes(), ON).expect("maps");
    let parsed = document::parse(&mapping, "1", source.as_bytes()).expect("indexed");
    parsed.grown.expect("a field was added").to_json()
}

#[test]
fn a_template_is_chosen_by_the_kind_of_value_and_a_detected_string_falls_back_to_string() {
    let by_kind = r#"{"dynamic_templates":[
        {"l":{"match_mapping_type":"long","mapping":{"type":"integer"}}},
        {"d":{"match_mapping_type":"double","mapping":{"type":"half_float"}}},
        {"b":{"match_mapping_type":"boolean","mapping":{"type":"keyword"}}},
        {"s":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}]}"#;
    let json = types_of(by_kind, r#"{"n":1,"f":1.5,"t":true,"w":"word"}"#);
    for want in [
        r#""n":{"type":"integer"}"#,
        r#""f":{"type":"half_float"}"#,
        r#""t":{"type":"keyword"}"#,
        r#""w":{"type":"keyword"}"#,
    ] {
        assert!(json.contains(want), "{json}");
    }
    // A string that numeric detection reads as a long takes the long template,
    // and when only a string template exists it takes that one.
    let detect = r#"{"numeric_detection":true,"dynamic_templates":[
        {"s":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}]}"#;
    let json = types_of(detect, r#"{"n":"12"}"#);
    assert!(json.contains(r#""n":{"type":"keyword"}"#), "{json}");
    let both = r#"{"numeric_detection":true,"dynamic_templates":[
        {"l":{"match_mapping_type":"long","mapping":{"type":"integer"}}},
        {"s":{"match_mapping_type":"string","mapping":{"type":"keyword"}}}]}"#;
    let json = types_of(both, r#"{"n":"12","w":"word"}"#);
    assert!(json.contains(r#""n":{"type":"integer"}"#), "{json}");
    assert!(json.contains(r#""w":{"type":"keyword"}"#), "{json}");
    // A date string takes the date template, else the string one.
    let date = r#"{"dynamic_templates":[
        {"d":{"match_mapping_type":"date","mapping":{"type":"keyword"}}}]}"#;
    let json = types_of(date, r#"{"when":"2024-01-02","w":"word"}"#);
    assert!(json.contains(r#""when":{"type":"keyword"}"#), "{json}");
    assert!(json.contains(r#""w":{"type":"text""#), "{json}");
}

#[test]
fn several_templates_read_back_in_order_as_a_list() {
    let text = r#"{"dynamic_templates":[{"a":{"match":"a*","mapping":{"type":"keyword"}}},{"b":{"match":"b*","mapping":{"type":"long"}}}]}"#;
    let mapping = Mapping::parse_with(text.as_bytes(), ON).expect("maps");
    assert_eq!(mapping.to_json(), text);
}
