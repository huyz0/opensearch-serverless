//! What a stored-template preview composes (docs/specs/stored-composable-template-preview/SPEC.md).

use oss_coordinator::templates::simulation::{Target, prepare};
use oss_doc::mapping::json::Json;

const TEMPLATE: &str = r#"{"index_patterns":["logs-*"],"composed_of":["base","more"],"template":{"aliases":{"{index}-w":{"is_write_index":true},"read":{"x":1}}}}"#;
const BASE: &str = r#"{"template":{"aliases":{"read":{},"base":{}}}}"#;
const MORE: &str = r#"{"template":{"aliases":{"read":{"y":2}},"mappings":{}}}"#;

fn preview(template: &str, base: &str, more: &str) -> Result<Json, String> {
    let stored = [("t", template.as_bytes())];
    let table = [("base", base.as_bytes()), ("more", more.as_bytes())];
    let prepared = prepare(
        stored.into_iter(),
        std::iter::empty(),
        Target::Index("logs-1"),
    )
    .map_err(|r| r.kind.to_owned())?
    .expect("a template matches");
    prepared
        .render(
            |name| table.iter().find(|(n, _)| *n == name).map(|(_, b)| *b),
            |_| Ok(()),
        )
        .map_err(|r| r.kind.to_owned())
}

fn aliases(rendered: &Json) -> Vec<(String, String)> {
    let Some(Json::Obj(members)) = rendered.get("template").and_then(|t| t.get("aliases")) else {
        return Vec::new();
    };
    members
        .iter()
        .map(|(name, value)| {
            let Json::Obj(opts) = value else {
                panic!("alias {name} is not an object");
            };
            let keys: Vec<&str> = opts.iter().map(|(k, _)| k.as_str()).collect();
            (name.clone(), keys.join(","))
        })
        .collect()
}

// AC-7
#[test]
fn aliases_merge_in_composed_order_and_the_later_template_wins() {
    let rendered = preview(TEMPLATE, BASE, MORE).expect("composes");
    assert_eq!(
        aliases(&rendered),
        vec![
            ("read".to_owned(), "x".to_owned()),
            ("base".to_owned(), String::new()),
            ("logs-1-w".to_owned(), "is_write_index".to_owned()),
        ]
    );
}

#[test]
fn no_aliases_is_an_empty_set_and_a_bad_shape_is_refused() {
    let none = r#"{"index_patterns":["logs-*"],"template":{}}"#;
    assert!(aliases(&preview(none, "{}", "{}").expect("composes")).is_empty());
    let bad = r#"{"index_patterns":["logs-*"],"template":{"aliases":[1]}}"#;
    assert_eq!(
        preview(bad, "{}", "{}").unwrap_err(),
        "unsupported_template_preview"
    );
}

#[test]
fn stored_mappings_are_refused_unless_empty() {
    let mapped = r#"{"index_patterns":["logs-*"],"template":{"mappings":{"properties":{}}}}"#;
    assert_eq!(
        preview(mapped, "{}", "{}").unwrap_err(),
        "unsupported_template_preview"
    );
    let empty = r#"{"index_patterns":["logs-*"],"template":{"mappings":{}}}"#;
    assert!(preview(empty, "{}", "{}").is_ok());
}
