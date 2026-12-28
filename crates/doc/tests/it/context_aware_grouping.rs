//! docs/specs/context-aware-segments AC-5: the root `context_aware_grouping`
//! names the one mapped field a segment's documents are grouped by, with
//! stock's refusals.

use oss_doc::mapping::Mapping;

fn parse(text: &str) -> Result<Mapping, String> {
    Mapping::parse(text.as_bytes()).map_err(|e| e.to_string())
}

const FIELDS: &str = r#""properties":{"tenant":{"type":"keyword"},"n":{"type":"integer"}}"#;

#[test]
fn a_grouping_of_one_mapped_field_is_kept_and_written_back() {
    let m = parse(&format!(
        r#"{{{FIELDS},"context_aware_grouping":{{"fields":["tenant"]}}}}"#
    ))
    .expect("accepted");
    assert_eq!(m.context_aware_grouping(), Some("tenant"));
    assert!(
        m.to_json()
            .contains(r#""context_aware_grouping":{"fields":["tenant"]}"#),
        "{}",
        m.to_json()
    );
    let again = parse(&m.to_json()).expect("round trip");
    assert_eq!(again.context_aware_grouping(), Some("tenant"));
}

#[test]
fn a_mapping_without_a_grouping_has_none() {
    let m = parse(&format!("{{{FIELDS}}}")).expect("accepted");
    assert_eq!(m.context_aware_grouping(), None);
    assert!(!m.to_json().contains("context_aware_grouping"));
}

#[test]
fn a_grouping_is_refused_as_stock_refuses_it() {
    let refused = |grouping: &str| {
        parse(&format!(
            r#"{{{FIELDS},"context_aware_grouping":{grouping}}}"#
        ))
        .unwrap_err()
    };
    assert!(refused("{}").contains("[fields] in context_aware_grouping is required"));
    assert!(
        refused(r#"{"fields":[]}"#)
            .contains("Expected [fields] in context_aware_grouping to have one value")
    );
    assert!(
        refused(r#"{"fields":["tenant","n"]}"#).contains(
            "Currently [fields] in context_aware_grouping does not support multiple values"
        )
    );
    assert!(refused(r#"{"fields":["nope"]}"#).contains("[fields] should be from properties"));
    assert!(
        refused(r#"{"fields":"tenant"}"#).contains("Expected [fields] to be a list of strings")
    );
}

fn scripted(script: &str) -> String {
    format!(r#"{{{FIELDS},"context_aware_grouping":{{"fields":["tenant"],"script":{script}}}}}"#)
}

#[test]
fn a_grouping_script_is_kept_and_written_back() {
    let m = parse(&scripted(
        r#"{"source":"ctx.tenant + \"-x\"","lang":"painless"}"#,
    ))
    .expect("accepted");
    assert_eq!(
        m.context_aware_grouping_script(),
        Some("ctx.tenant + \"-x\"")
    );
    let again = parse(&m.to_json()).expect("round trip");
    assert_eq!(
        again.context_aware_grouping_script(),
        m.context_aware_grouping_script()
    );
    assert_eq!(
        parse(&scripted(r#"{"source":"1"}"#))
            .unwrap()
            .context_aware_grouping_script(),
        Some("1")
    );
}

#[test]
fn a_grouping_script_in_another_language_or_without_source_is_refused() {
    let err = parse(&scripted(r#"{"source":"1","lang":"mustache"}"#)).unwrap_err();
    assert!(
        err.contains("context_aware_grouping only supports painless script"),
        "{err}"
    );
    assert!(parse(&scripted(r#"{"lang":"painless"}"#)).is_err());
    assert!(parse(&scripted(r#"{"source":"1","bogus":1}"#)).is_err());
    assert!(parse(&scripted("7")).is_err());
}

#[test]
fn a_grouping_script_cannot_change_on_a_mapping_update() {
    let a = parse(&scripted(r#"{"source":"ctx.tenant"}"#)).unwrap();
    let b = parse(&scripted(r#"{"source":"ctx.tenant + 1"}"#)).unwrap();
    let err = a.merge(&b).unwrap_err().to_string();
    assert!(err.contains("Cannot update parameter [script]"), "{err}");
    assert!(a.merge(&a).is_ok());
}

#[test]
fn a_grouping_cannot_change_on_a_mapping_update() {
    let a = parse(&format!(
        r#"{{{FIELDS},"context_aware_grouping":{{"fields":["tenant"]}}}}"#
    ))
    .unwrap();
    let other = parse(&format!(
        r#"{{{FIELDS},"context_aware_grouping":{{"fields":["n"]}}}}"#
    ))
    .unwrap();
    assert!(a.merge(&other).is_err());
    let plain = parse(&format!("{{{FIELDS}}}")).unwrap();
    assert_eq!(
        a.merge(&plain).unwrap().context_aware_grouping(),
        Some("tenant")
    );
}
