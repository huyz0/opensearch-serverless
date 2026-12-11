//! docs/specs/match-only-text: `match_only_text` is a text field that keeps its
//! own name in the mapping.

use oss_doc::mapping::Mapping;

fn parse(body: &str) -> Result<Mapping, String> {
    Mapping::parse(body.as_bytes()).map_err(|e| format!("{e:?}"))
}

// AC-1
#[test]
fn a_match_only_text_field_renders_under_its_own_name() {
    let m = parse(
        r#"{"properties":{"a":{"type":"match_only_text","fields":{"b":{"type":"match_only_text"}}}},"dynamic_templates":[{"s":{"match":"x*","mapping":{"type":"match_only_text"}}}]}"#,
    )
    .expect("mapping");
    let text = m.to_json();
    assert!(text.contains(r#""a":{"type":"match_only_text""#), "{text}");
    assert!(text.contains(r#""b":{"type":"match_only_text"}"#), "{text}");
    assert_eq!(text.matches("match_only_text").count(), 3, "{text}");
}

// AC-2
#[test]
fn text_and_match_only_text_do_not_merge() {
    let text = parse(r#"{"properties":{"a":{"type":"text"}}}"#).expect("text");
    let mot = parse(r#"{"properties":{"a":{"type":"match_only_text"}}}"#).expect("mot");
    let e = text.merge(&mot).map(|_| ()).unwrap_err();
    assert!(
        format!("{e:?}").contains("cannot be changed from type [text] to [match_only_text]"),
        "{e:?}"
    );
    assert!(mot.merge(&mot).is_ok());
}
