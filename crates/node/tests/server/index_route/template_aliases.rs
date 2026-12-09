//! docs/specs/template-aliases: the aliases a matching template gives a create.

use super::*;

use oss_meta::Target;

const WITH_ALIASES: &str = r#"{"index_patterns":["logs-*"],"composed_of":["base"],"template":{"aliases":{"all-logs":{},"mine":{"is_write_index":true}}}}"#;
const BASE: &str = r#"{"template":{"aliases":{"from-base":{},"mine":{}}}}"#;

fn members(r: &Rig, alias: &str) -> Vec<String> {
    let mut buf = vec![0u8; BUF];
    match r.descriptors.resolve(alias, &mut buf).expect("read").target {
        Target::Alias(a) => a.indices.iter().map(|i| i.to_string()).collect(),
        _ => Vec::new(),
    }
}

// AC-1
#[test]
fn a_create_joins_the_aliases_of_its_template_and_components() {
    let r = templated_rig(&[
        (DocKind::IndexTemplate, "logs", WITH_ALIASES),
        (DocKind::ComponentTemplate, "base", BASE),
    ]);
    assert_eq!(call(&r, "PUT", "/logs-1", None).status, 200);
    for alias in ["all-logs", "from-base", "mine"] {
        assert_eq!(members(&r, alias), ["logs-1"], "{alias}");
    }
    assert_eq!(call(&r, "PUT", "/other", None).status, 200);
    assert_eq!(members(&r, "all-logs"), ["logs-1"], "other does not join");
}

// AC-2
#[test]
fn an_alias_of_the_request_replaces_the_template_one_of_its_name() {
    let r = templated_rig(&[
        (DocKind::IndexTemplate, "logs", WITH_ALIASES),
        (DocKind::ComponentTemplate, "base", BASE),
    ]);
    let body = r#"{"aliases":{"mine":{},"extra":{}}}"#;
    assert_eq!(call(&r, "PUT", "/logs-2", Some(body)).status, 200);
    for alias in ["all-logs", "mine", "extra"] {
        assert_eq!(members(&r, alias), ["logs-2"], "{alias}");
    }
}

// AC-6
#[test]
fn an_index_placeholder_in_a_template_alias_is_the_index_name() {
    let r = templated_rig(&[(
        DocKind::IndexTemplate,
        "logs",
        r#"{"index_patterns":["logs-*"],"template":{"aliases":{"{index}-read":{},"all-logs":{}}}}"#,
    )]);
    assert_eq!(call(&r, "PUT", "/logs-1", None).status, 200);
    assert_eq!(call(&r, "PUT", "/logs-2", None).status, 200);
    assert_eq!(members(&r, "logs-1-read"), ["logs-1"]);
    assert_eq!(members(&r, "logs-2-read"), ["logs-2"]);
    assert_eq!(members(&r, "all-logs").len(), 2);
}
