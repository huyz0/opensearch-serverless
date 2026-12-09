//! docs/specs/template-aliases: what is checked of a template's aliases when it is stored.

use super::*;

fn put(r: &Rig, name: &str, template: &str) -> (u16, String) {
    let body = format!(r#"{{"index_patterns":["a"],{template}}}"#);
    let reply = call(r, "PUT", &format!("/_index_template/{name}"), Some(&body));
    (reply.status, text(&reply))
}

// AC-3
#[test]
fn what_a_template_alias_cannot_be_is_refused_and_stored_nothing() {
    let r = rig();
    let ok = r#""template":{"aliases":{"x":{},"w":{"is_write_index":true}}}"#;
    assert_eq!(put(&r, "ok", ok).0, 200);
    for (name, template, status) in [
        ("p", r#""template":{"aliases":{"{index}-x":{}}}"#, 501),
        (
            "f",
            r#""template":{"aliases":{"x":{"filter":{"term":{"a":1}}}}}"#,
            501,
        ),
        ("q", r#""template":{"aliases":{"x":"y"}}"#, 400),
        ("u", r#""template":{"aliases":{"Upper":{}}}"#, 400),
        (
            "w",
            r#""template":{"aliases":{"x":{"is_write_index":"yes"}}}"#,
            400,
        ),
        (
            "d",
            r#""data_stream":{},"template":{"aliases":{"x":{}}}"#,
            400,
        ),
    ] {
        let (got, body) = put(&r, name, template);
        assert_eq!(got, status, "{name}: {body}");
        assert_eq!(
            call(&r, "GET", &format!("/_index_template/{name}"), None).status,
            404,
            "{name}"
        );
    }
}

// AC-7
#[test]
fn a_preview_names_the_aliases_a_create_would_give() {
    let r = rig();
    let body = r#"{"index_patterns":["logs-*"],"template":{"aliases":{"read":{},"all":{"is_write_index":true}}}}"#;
    let stored = call(&r, "PUT", "/_index_template/logs", Some(body));
    assert_eq!(stored.status, 200, "{}", text(&stored));
    let preview = call(&r, "POST", "/_index_template/_simulate_index/logs-9", None);
    assert_eq!(preview.status, 200, "{}", text(&preview));
    let preview: serde_json::Value = serde_json::from_slice(&preview.body).expect("JSON");
    assert_eq!(
        preview["template"]["aliases"],
        serde_json::json!({"read": {}, "all": {"is_write_index": true}})
    );
}
