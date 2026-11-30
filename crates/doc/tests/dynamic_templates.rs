//! `dynamic_templates` choose the mapping of the fields a document adds, as
//! the stock recordings in `fixtures/compat/geo/point-options.json` show.

use oss_doc::document;
use oss_doc::mapping::{Mapping, ParseOptions};

const ON: ParseOptions = ParseOptions {
    knn: None,
    knn_models: false,
    nested: false,
    geo: true,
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
