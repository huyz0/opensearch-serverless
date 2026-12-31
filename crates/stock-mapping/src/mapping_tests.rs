//! Tests of mapping parse, merge and source.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use oss_doc::mapping::json;

use super::*;
use crate::error::Kind;

fn ctx() -> IndexContext {
    IndexContext::from_settings("i", std::iter::empty()).unwrap()
}

fn parse(text: &str, existing_type: Option<&str>) -> Result<Mapping> {
    Mapping::parse(
        &ctx(),
        SINGLE_MAPPING_NAME,
        existing_type,
        &json::parse(text.as_bytes()).unwrap(),
        Source::Update,
    )
}

#[test]
fn the_type_is_unwrapped_by_name_or_by_the_existing_type() {
    let m = parse(
        r#"{"legacy":{"properties":{"a":{"type":"long"}}}}"#,
        Some("legacy"),
    )
    .unwrap();
    assert_eq!(m.type_name(), "legacy");
    let m = parse(r#"{"_doc":null}"#, None).unwrap();
    assert_eq!(m.source(&ctx()), r#"{"_doc":{}}"#);
    let err = parse(
        r#"{"properties":{"a":{"type":"long"}},"legacy":1}"#,
        Some("legacy"),
    )
    .unwrap_err();
    assert_eq!(
        err.message,
        "Root mapping definition has unsupported parameters:  [legacy : 1]"
    );
}

#[test]
fn shapes_java_would_break_on_are_refused() {
    for text in [r#"[]"#, r#"{"_doc":5}"#, r#"{"_doc":{"_meta":5}}"#] {
        let err = Mapping::parse(
            &ctx(),
            "_doc",
            None,
            &json::parse(text.as_bytes()).unwrap(),
            Source::Update,
        )
        .unwrap_err();
        assert_eq!(err.kind, Kind::Unsupported, "{text}");
    }
}

#[test]
fn a_null_meta_is_no_meta_and_a_merge_keeps_the_old_one() {
    let c = ctx();
    let with_meta = parse(r#"{"_doc":{"_meta":{"a":1}}}"#, None)
        .unwrap()
        .settle(&c, Source::Update)
        .unwrap();
    let without = parse(r#"{"_doc":{"_meta":null}}"#, None).unwrap();
    let merged = with_meta
        .merge(&c, &without)
        .unwrap()
        .settle(&c, Source::Update)
        .unwrap();
    assert_eq!(merged.source(&c), r#"{"_doc":{"_meta":{"a":1}}}"#);
}

#[test]
fn a_settled_mapping_keeps_the_source_written_before_the_includes_were_fixed() {
    let c = ctx();
    let text = r#"{"_doc":{"properties":{"n":{"type":"nested","include_in_parent":true,"include_in_root":true}}}}"#;
    let parsed = parse(text, None).unwrap();
    let settled = parsed.clone().settle(&c, Source::Update).unwrap();
    assert_eq!(settled.source(&c), text);
    assert_ne!(settled.render(&c), text);
    assert_eq!(parsed.source(&c), text);
}
