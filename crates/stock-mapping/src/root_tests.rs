//! Tests of the root object and its options.
//!
//! Compiled only under `#[cfg(test)]` from the parent module.

use oss_doc::mapping::json::{self, Json};

use super::*;
use crate::error::Kind;

fn ctx() -> IndexContext {
    IndexContext::from_settings("i", std::iter::empty()).unwrap()
}

fn members(text: &str) -> Members {
    match json::parse(text.as_bytes()).unwrap() {
        Json::Obj(m) => m,
        other => panic!("not an object: {other:?}"),
    }
}

fn parse(text: &str, trusted: bool) -> Result<Root> {
    Root::parse(&ctx(), "_doc", &mut members(text), trusted)
}

fn written(root: &Root) -> String {
    let mut out = Out::new();
    out.begin_object();
    root.write(&ctx(), &mut out, |_| {});
    out.end_object();
    out.finish()
}

#[test]
fn root_parse_refuses_what_the_port_does_not_follow_by_name() {
    for key in [
        "disable_objects",
        "composite",
        "context_aware_grouping",
        "dynamic_properties",
    ] {
        let err = parse(&format!(r#"{{"{key}":{{}}}}"#), false).unwrap_err();
        assert_eq!(err.kind, Kind::Unsupported, "{key}");
        assert!(err.message.contains(key), "{}", err.message);
    }
}

#[test]
fn unknown_root_keys_are_left_for_the_caller() {
    let mut m = members(r#"{"x":1,"dynamic":"strict","date_detection":true}"#);
    let root = Root::parse(&ctx(), "_doc", &mut m, false).unwrap();
    assert_eq!(m.len(), 1);
    assert_eq!(
        written(&root),
        r#"{"_doc":{"dynamic":"strict","date_detection":true}}"#
    );
}

#[test]
fn dynamic_date_formats_take_lists_none_and_one_known_format() {
    let root = parse(r#"{"date_formats":"yyyy-MM-dd"}"#, false).unwrap();
    assert_eq!(
        written(&root),
        r#"{"_doc":{"dynamic_date_formats":["yyyy-MM-dd"]}}"#
    );
    let err = parse(r#"{"dynamic_date_formats":[5]}"#, false).unwrap_err();
    assert_eq!(
        err.to_string(),
        "IllegalArgumentException: Invalid format: [5]: expected string value"
    );
    for unknown in [r#""8yyyy""#, r#""bogus_name""#] {
        let err = parse(&format!(r#"{{"dynamic_date_formats":{unknown}}}"#), false).unwrap_err();
        assert_eq!(err.kind, Kind::Unsupported, "{unknown}");
    }
}

#[test]
fn template_shapes_java_refuses_or_this_port_does_not_follow() {
    let cases = [
        (r#"[{"a":5}]"#, Kind::Unsupported),
        (r#"[5]"#, Kind::Unsupported),
        (r#"[{"a":{"match":"x","mapping":5}}]"#, Kind::Unsupported),
        (
            r#"[{"a":{"match_mapping_type":"knn_vector","mapping":{}}}]"#,
            Kind::Unsupported,
        ),
        (
            r#"[{"a":{"match":"x","match_pattern":"regex","mapping":{}}}]"#,
            Kind::Unsupported,
        ),
    ];
    for (templates, kind) in cases {
        let err = parse(&format!(r#"{{"dynamic_templates":{templates}}}"#), false).unwrap_err();
        assert_eq!(err.kind, kind, "{templates}: {err}");
    }
}

#[test]
fn a_template_is_written_as_java_writes_it() {
    let text = r#"{"dynamic_templates":[{"t":{"path_match":"a.*","match_mapping_type":"*","match_pattern":"regex","mapping":{"z":[1],"a":{"y":1,"b":2}}}},{"u":{"unmatch":"q","match_mapping_type":"long","mapping":{}}}]}"#;
    let root = parse(text, true).unwrap();
    assert_eq!(
        written(&root),
        r#"{"_doc":{"dynamic_templates":[{"t":{"path_match":"a.*","match_pattern":"regex","mapping":{"a":{"y":1,"b":2},"z":[1]}}},{"u":{"unmatch":"q","match_mapping_type":"long","mapping":{}}}]}}"#
    );
}

#[test]
fn a_merge_keeps_options_the_update_does_not_give() {
    let c = ctx();
    let existing = parse(
        r#"{"numeric_detection":true,"dynamic_templates":[],"date_formats":"none"}"#,
        true,
    )
    .unwrap();
    let update = parse(r#"{"date_detection":false}"#, false).unwrap();
    let merged = existing.merge(&c, &update).unwrap();
    assert_eq!(
        written(&merged),
        r#"{"_doc":{"dynamic_date_formats":[],"dynamic_templates":[],"date_detection":false,"numeric_detection":true}}"#
    );
    assert!(merged.object.mappers.is_empty());
}
