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
        ("p", r#""template":{"aliases":{"{other}-x":{}}}"#, 501),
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
