//! docs/specs/template-aliases: what is checked when a template is stored.

use super::*;

// AC-1
#[test]
fn template_aliases_and_settings_are_checked_when_stored() {
    let r = rig();
    let ok =
        r#"{"index_patterns":["a"],"template":{"aliases":{"x":{},"w":{"is_write_index":true}}}}"#;
    assert_eq!(call(&r, "PUT", "/_index_template/ok", Some(ok)).status, 200);
    for (name, body) in [
        (
            "p",
            r#"{"index_patterns":["a"],"template":{"aliases":{"{index}-x":{}}}}"#,
        ),
        (
            "q",
            r#"{"index_patterns":["a"],"template":{"aliases":{"x":"y"}}}"#,
        ),
        (
            "s",
            r#"{"index_patterns":["a"],"template":{"settings":{"index.blocks.write":true}}}"#,
        ),
    ] {
        let reply = call(&r, "PUT", &format!("/_index_template/{name}"), Some(body));
        assert!(
            reply.status == 400 || reply.status == 501,
            "{name}: {}",
            text(&reply)
        );
        assert_eq!(
            call(&r, "GET", &format!("/_index_template/{name}"), None).status,
            404,
            "{name}"
        );
    }
    let shards = r#"{"index_patterns":["a"],"template":{"settings":{"number_of_shards":2,"number_of_replicas":0}}}"#;
    assert_eq!(
        call(&r, "PUT", "/_index_template/sh", Some(shards)).status,
        200
    );
}
