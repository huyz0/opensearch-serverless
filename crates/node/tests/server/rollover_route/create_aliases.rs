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
    for (name, body, status) in [
        ("f", r#"{"aliases":{"x":{"filter":{"term":{"a":1}}}}}"#, 501),
        ("g", r#"{"aliases":{"x":{"routing":"1"}}}"#, 501),
        ("h", r#"{"aliases":{"*":{}}}"#, 501),
        ("i", r#"{"aliases":{"x":{"is_write_index":"yes"}}}"#, 400),
        ("j", r#"{"aliases":{"x":"y"}}"#, 400),
    ] {
        let reply = call(&r, "PUT", &format!("/{name}"), Some(body));
        assert_eq!(reply.status, status, "{name}: {}", reply.text());
        assert_eq!(
            call(&r, "HEAD", &format!("/{name}"), None).status,
            404,
            "{name}"
        );
    }
}

// AC-4
#[test]
fn an_alias_named_as_an_index_or_a_second_write_index_is_refused_and_makes_nothing() {
    let r = rig();
    assert_eq!(call(&r, "PUT", "/taken", None).status, 200);
    let same = call(&r, "PUT", "/k", Some(r#"{"aliases":{"k":{}}}"#));
    assert_eq!(same.status, 400, "{}", same.text());
    assert!(
        same.text().contains("invalid_alias_name_exception"),
        "{}",
        same.text()
    );
    let taken = call(
        &r,
        "PUT",
        "/b-1",
        Some(r#"{"aliases":{"ok":{},"taken":{}}}"#),
    );
    assert_eq!(taken.status, 400, "{}", taken.text());
    assert!(
        taken.text().contains("invalid_alias_name_exception"),
        "{}",
        taken.text()
    );
    assert_eq!(call(&r, "HEAD", "/b-1", None).status, 404);
    assert_eq!(call(&r, "GET", "/_alias/ok", None).status, 404);
    let first = r#"{"aliases":{"w":{"is_write_index":true}}}"#;
    assert_eq!(call(&r, "PUT", "/w-1", Some(first)).status, 200);
    let second = call(&r, "PUT", "/w-2", Some(first));
    assert_eq!(second.status, 400, "{}", second.text());
    assert!(
        second.text().contains("already has a write index"),
        "{}",
        second.text()
    );
    assert_eq!(call(&r, "HEAD", "/w-2", None).status, 404);
}
