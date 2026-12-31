//! docs/specs/write-auto-create: a booted node makes the index a write names
//! while `action.auto_create_index` allows the name.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::Value;

use crate::support;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, Value) {
    let r = support::request(node.addr(), method, target, body.map(str::as_bytes));
    let text = r.text();
    (
        r.status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    )
}

/// Sets `action.auto_create_index` and waits for a write to a throwaway name to
/// be answered as `value` says it should.
fn set(node: &Node, value: &str, probe: &str, creates: bool) {
    let body = format!(r#"{{"persistent":{{"action.auto_create_index":{value}}}}}"#);
    let (status, answer) = call(node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(status, 200, "{answer}");
    let started = Instant::now();
    loop {
        let (_, doc) = call(
            node,
            "PUT",
            &format!("/{probe}/_doc/1?require_alias=false"),
            Some("{}"),
        );
        let made = doc["result"] == "created";
        if made == creates {
            return;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "{doc}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn exists(node: &Node, index: &str) -> bool {
    call(node, "HEAD", &format!("/{index}"), None).0 == 200
}

// AC-2
#[test]
fn a_write_to_a_missing_index_makes_it_and_the_document_is_found() {
    let dir = TempDir::new("boot-auto-create-doc");
    let node = boot(dir.path());
    let (status, body) = call(
        &node,
        "POST",
        "/fresh/_doc?refresh=true",
        Some(r#"{"a":1}"#),
    );
    assert_eq!(status, 201, "{body}");
    assert!(exists(&node, "fresh"));
    let (status, body) = call(
        &node,
        "PUT",
        "/made/_create/1?refresh=true",
        Some(r#"{"a":2}"#),
    );
    assert_eq!(status, 201, "{body}");
    let (_, found) = call(&node, "GET", "/fresh/_search", None);
    assert_eq!(found["hits"]["total"]["value"], 1, "{found}");
}

// AC-3
#[test]
fn a_bulk_makes_each_index_it_names_and_leaves_deletes_and_aliases_alone() {
    let dir = TempDir::new("boot-auto-create-bulk");
    let node = boot(dir.path());
    let body = concat!(
        "{\"index\":{\"_id\":\"1\"}}\n{\"a\":1}\n",
        "{\"index\":{\"_index\":\"other\",\"_id\":\"1\"}}\n{\"a\":2}\n",
        "{\"create\":{\"_id\":\"2\"}}\n{\"a\":3}\n",
        "{\"delete\":{\"_index\":\"gone\",\"_id\":\"1\"}}\n",
        "{\"index\":{\"_index\":\"viaalias\",\"_id\":\"1\",\"require_alias\":true}}\n{\"a\":4}\n",
    );
    let (status, answer) = call(&node, "POST", "/bulkdefault/_bulk", Some(body));
    assert_eq!(status, 200, "{answer}");
    let items = answer["items"].as_array().expect("items");
    let statuses: Vec<i64> = items
        .iter()
        .map(|i| {
            i.as_object()
                .and_then(|o| o.values().next())
                .map_or(0, |v| v["status"].as_i64().unwrap_or(0))
        })
        .collect();
    assert_eq!(statuses, [201, 201, 201, 404, 404], "{answer}");
    assert!(exists(&node, "bulkdefault"));
    assert!(exists(&node, "other"));
    assert!(!exists(&node, "gone"));
    assert!(!exists(&node, "viaalias"));
}

// AC-8
#[test]
fn an_update_makes_the_index_then_answers_for_the_document() {
    let dir = TempDir::new("boot-auto-create-update");
    let node = boot(dir.path());
    // No document and no upsert: the index is made and the update's own answer is a 404.
    let (status, body) = call(&node, "POST", "/upd/_update/1", Some(r#"{"doc":{"a":1}}"#));
    assert_eq!(status, 404, "{body}");
    assert_eq!(
        body["error"]["type"], "document_missing_exception",
        "{body}"
    );
    assert!(exists(&node, "upd"));
    // An upsert on a missing index makes both.
    let (status, body) = call(
        &node,
        "POST",
        "/upd2/_update/1?refresh=true",
        Some(r#"{"doc":{"a":1},"doc_as_upsert":true}"#),
    );
    assert_eq!(status, 201, "{body}");
    assert!(exists(&node, "upd2"));
}

// AC-4
#[test]
fn the_setting_refuses_names_and_a_minus_pattern_refuses_before_a_plus_one() {
    let dir = TempDir::new("boot-auto-create-setting");
    let node = boot(dir.path());
    set(&node, "false", "probe1", false);
    let (status, body) = call(&node, "PUT", "/nope/_doc/1", Some("{}"));
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["type"], "index_not_found_exception", "{body}");
    assert!(!exists(&node, "nope"));
    set(&node, r#""-logs-bad*,+logs-*""#, "logs-probe", true);
    let (status, body) = call(&node, "PUT", "/logs-bad-1/_doc/1", Some("{}"));
    assert_eq!(status, 404, "{body}");
    let (status, body) = call(&node, "PUT", "/logs-good/_doc/1", Some("{}"));
    assert_eq!(status, 201, "{body}");
    let (status, body) = call(&node, "PUT", "/metrics-1/_doc/1", Some("{}"));
    assert_eq!(status, 404, "{body}");
}

// AC-5
#[test]
fn an_empty_pattern_is_refused_and_changes_nothing() {
    let dir = TempDir::new("boot-auto-create-bad");
    let node = boot(dir.path());
    let (status, body) = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"action.auto_create_index":"a,,b"}}"#),
    );
    assert_eq!(status, 400, "{body}");
    let (status, body) = call(&node, "PUT", "/still/_doc/1", Some("{}"));
    assert_eq!(status, 201, "{body}");
}

// AC-7
#[test]
fn a_secured_administrators_write_to_a_missing_index_makes_it() {
    let dir = TempDir::new("boot-auto-create-secured");
    let root = dir.path().display().to_string();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_SECURITY_ADMIN_USER" => Some("admin".to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        _ => None,
    })
    .expect("valid");
    let node = start(&config).expect("starts");
    let send = |method: &str, target: &str, body: Option<&str>| {
        support::request_as(
            node.addr(),
            method,
            target,
            body.map(str::as_bytes),
            Some("admin:Adm1n!Password"),
        )
    };
    let wrote = send("PUT", "/sec/_doc/1", Some("{}"));
    assert_eq!(wrote.status, 201, "{}", wrote.text());
    assert_eq!(send("HEAD", "/sec", None).status, 200);
}
