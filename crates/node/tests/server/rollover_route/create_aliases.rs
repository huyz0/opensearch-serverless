//! docs/specs/create-aliases: the aliases a create body names.

use super::*;

fn members(r: &Rig, alias: &str) -> serde_json::Value {
    json(&call(r, "GET", &format!("/_alias/{alias}"), None))
}

// AC-1
#[test]
fn a_create_adds_the_index_to_each_alias_it_names() {
    let r = rig();
    let reply = call(
        &r,
        "PUT",
        "/logs-1",
        Some(r#"{"aliases":{"logs":{},"w":{"is_write_index":true}}}"#),
    );
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert_eq!(
        members(&r, "logs"),
        serde_json::json!({"logs-1": {"aliases": {"logs": {}}}})
    );
    assert_eq!(
        members(&r, "w"),
        serde_json::json!({"logs-1": {"aliases": {"w": {"is_write_index": true}}}})
    );
}

// AC-2
#[test]
fn a_second_index_joins_an_alias_the_first_made() {
    let r = rig();
    for index in ["a-1", "a-2"] {
        let body = r#"{"aliases":{"shared":{}}}"#;
        assert_eq!(
            call(&r, "PUT", &format!("/{index}"), Some(body)).status,
            200
        );
    }
    let both = members(&r, "shared");
    assert!(
        both.get("a-1").is_some() && both.get("a-2").is_some(),
        "{both}"
    );
}

// AC-3
#[test]
fn what_an_alias_cannot_do_here_is_refused_before_the_index_exists() {
    let r = rig();
    for (name, body) in [
        ("f", r#"{"aliases":{"x":{"filter":{"term":{"a":1}}}}}"#),
        ("g", r#"{"aliases":{"x":{"routing":"1"}}}"#),
        ("h", r#"{"aliases":{"*":{}}}"#),
        ("i", r#"{"aliases":{"x":{"is_write_index":"yes"}}}"#),
    ] {
        let reply = call(&r, "PUT", &format!("/{name}"), Some(body));
        assert!(
            reply.status == 400 || reply.status == 501,
            "{name}: {}",
            reply.text()
        );
        assert_eq!(
            call(&r, "HEAD", &format!("/{name}"), None).status,
            404,
            "{name}"
        );
    }
}

// AC-4
#[test]
fn an_alias_that_cannot_be_added_is_told_with_the_index_named_as_made() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/taken", None).status, 200);
    let reply = call(&r, "PUT", "/b-1", Some(r#"{"aliases":{"taken":{}}}"#));
    assert!(reply.status >= 400, "{}", reply.text());
    assert!(
        reply.text().contains("index [b-1] was created but"),
        "{}",
        reply.text()
    );
    assert_eq!(call(&r, "HEAD", "/b-1", None).status, 200);
}
