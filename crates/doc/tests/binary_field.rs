//! docs/specs/binary-field: `binary` in a mapping and in a document: a base64
//! value that lives in `_source` alone, adding no field.

use oss_doc::document;
use oss_doc::mapping::Mapping;

fn mapping(body: &str) -> Result<Mapping, String> {
    Mapping::parse(body.as_bytes()).map_err(|e| format!("{e:?}"))
}

fn parsed(source: &str) -> Result<Vec<String>, String> {
    let m = mapping(r#"{"properties":{"blob":{"type":"binary"},"name":{"type":"keyword"}}}"#)?;
    document::parse(&m, "1", source.as_bytes())
        .map(|d| d.fields.into_iter().map(|(name, _)| name).collect())
        .map_err(|e| format!("{e:?}"))
}

// AC-1
#[test]
fn a_binary_field_is_accepted_and_renders_as_binary() {
    let m = mapping(r#"{"properties":{"blob":{"type":"binary"}}}"#).expect("mapping");
    let text = m.to_json();
    assert!(text.contains(r#""blob":{"type":"binary"}"#), "{text}");
}

// AC-2
#[test]
fn a_base64_value_adds_no_field_and_nothing_else_is_dropped() {
    let names = parsed(r#"{"blob":"U29tZSBiaW5hcnkgYmxvYg==","name":"a"}"#).expect("parses");
    assert!(names.iter().all(|n| n != "blob"), "{names:?}");
    assert!(names.iter().any(|n| n == "name"), "{names:?}");
    assert!(parsed(r#"{"blob":null}"#).is_ok());
    assert!(parsed(r#"{"blob":""}"#).is_ok());
}

// AC-3
#[test]
fn a_value_that_is_not_base64_is_refused() {
    for body in [
        r#"{"blob":"not base64!"}"#,
        r#"{"blob":"QQ"}"#,
        r#"{"blob":5}"#,
        r#"{"blob":{"a":1}}"#,
    ] {
        let error = parsed(body).expect_err(body);
        assert!(error.contains("blob"), "{body}: {error}");
    }
}

// AC-4
#[test]
fn doc_values_and_store_are_refused_as_unsupported() {
    for param in ["doc_values", "store"] {
        let body = format!(r#"{{"properties":{{"blob":{{"type":"binary","{param}":true}}}}}}"#);
        let error = mapping(&body).expect_err(&body);
        assert!(error.contains(param) && error.contains("binary"), "{error}");
    }
    assert!(
        mapping(r#"{"properties":{"blob":{"type":"binary","doc_values":false,"store":false}}}"#)
            .is_ok()
    );
}
