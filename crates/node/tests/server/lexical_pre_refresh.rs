//! The existing lexical WAL overlay through the public REST entry point.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

use crate::support;

#[path = "lexical_pre_refresh/cost.rs"]
mod cost;

fn config(root: &std::path::Path, overlay: bool) -> NodeConfig {
    let root = root.display().to_string();
    NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "lexical",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_TAIL_OVERLAY" => {
                    if overlay {
                        "true"
                    } else {
                        "false"
                    }
                }
                _ => return None,
            }
            .to_owned(),
        )
    })
    .unwrap()
}

fn call(node: &Node, method: &str, path: &str, body: Option<Value>) -> Value {
    let body = body.map(|v| v.to_string());
    let reply = support::request(
        node.addr(),
        method,
        path,
        body.as_deref().map(str::as_bytes),
    );
    assert!(
        reply.status < 300,
        "{method} {path}: {} {}",
        reply.status,
        reply.text()
    );
    serde_json::from_str(&reply.text()).unwrap()
}

fn create(node: &Node) {
    call(
        node,
        "PUT",
        "/lexical",
        Some(json!({
            "settings":{"refresh_interval":"-1", "number_of_replicas":0},
            "mappings":{"properties":{"text":{"type":"text"}}}
        })),
    );
}

fn search(node: &Node, query: Value) -> Value {
    call(
        node,
        "POST",
        "/lexical/_search",
        Some(json!({"query":query})),
    )
}

fn ids(result: &Value) -> Vec<String> {
    let mut ids: Vec<_> = result["hits"]["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| hit["_id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    assert_eq!(result["hits"]["total"]["value"], ids.len());
    ids
}

fn eventually(node: &Node, expected: &[&str]) -> Value {
    let start = Instant::now();
    loop {
        let result = search(node, json!({"match_all":{}}));
        if ids(&result) == expected {
            return result;
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{result}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

// docs/specs/lexical-pre-refresh AC-1
#[test]
#[ignore = "slow"]
fn lexical_tail_replaces_and_deletes_existing_ids_before_refresh() {
    let dir = TempDir::new("lexical-pre-refresh");
    let node = start(&config(dir.path(), true)).unwrap();
    create(&node);
    for id in ["replace", "delete"] {
        call(
            &node,
            "PUT",
            &format!("/lexical/_doc/{id}?refresh=true"),
            Some(json!({"text":"old brown fox"})),
        );
    }
    assert_eq!(
        ids(&search(&node, json!({"match_phrase":{"text":"brown fox"}}))),
        ["delete", "replace"]
    );
    call(
        &node,
        "PUT",
        "/lexical/_doc/insert",
        Some(json!({"text":"new red fox"})),
    );
    call(
        &node,
        "PUT",
        "/lexical/_doc/replace",
        Some(json!({"text":"new red fox"})),
    );
    call(&node, "DELETE", "/lexical/_doc/delete", None);
    let result = eventually(&node, &["insert", "replace"]);
    for hit in result["hits"]["hits"].as_array().unwrap() {
        assert_eq!(hit["_source"]["text"], "new red fox");
    }
    assert!(ids(&search(&node, json!({"match_phrase":{"text":"brown fox"}}))).is_empty());
    assert_eq!(
        ids(&search(&node, json!({"match_phrase":{"text":"red fox"}}))),
        ["insert", "replace"]
    );
    call(
        &node,
        "POST",
        "/lexical/_update/replace",
        Some(json!({"doc":{"text":"updated silver fox"}})),
    );
    let started = Instant::now();
    loop {
        let updated = search(&node, json!({"match_phrase":{"text":"silver fox"}}));
        if ids(&updated) == ["replace"] {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{updated}");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        ids(&search(&node, json!({"match_phrase":{"text":"red fox"}}))),
        ["insert"]
    );
    call(&node, "POST", "/lexical/_refresh", None);
    assert_eq!(
        ids(&search(&node, json!({"match_all":{}}))),
        ["insert", "replace"]
    );
    assert_eq!(
        ids(&search(
            &node,
            json!({"match_phrase":{"text":"silver fox"}})
        )),
        ["replace"]
    );
    assert_eq!(
        ids(&search(&node, json!({"match_phrase":{"text":"red fox"}}))),
        ["insert"]
    );
}

// docs/specs/lexical-pre-refresh AC-2
#[test]
fn overlay_off_search_waits_for_refresh_while_get_is_realtime() {
    let dir = TempDir::new("lexical-refresh-baseline");
    let node = start(&config(dir.path(), false)).unwrap();
    create(&node);
    call(
        &node,
        "PUT",
        "/lexical/_doc/base?refresh=true",
        Some(json!({"text":"baseline"})),
    );
    assert_eq!(ids(&search(&node, json!({"match_all":{}}))), ["base"]);
    call(
        &node,
        "PUT",
        "/lexical/_doc/a",
        Some(json!({"text":"brown fox"})),
    );
    assert_eq!(ids(&search(&node, json!({"match_all":{}}))), ["base"]);
    let old = support::request(node.addr(), "GET", "/lexical/_doc/a?realtime=false", None);
    assert_eq!(old.status, 404, "{}", old.text());
    let got = call(&node, "GET", "/lexical/_doc/a", None);
    assert_eq!(got["_source"]["text"], "brown fox");
    assert_eq!(ids(&search(&node, json!({"match_all":{}}))), ["base"]);
    call(&node, "POST", "/lexical/_refresh", None);
    assert_eq!(
        ids(&search(&node, json!({"match_phrase":{"text":"brown fox"}}))),
        ["a"]
    );
}

// docs/specs/lexical-pre-refresh AC-4
#[test]
#[ignore = "slow"]
fn acknowledged_tail_survives_crash_and_owner_recovery() {
    let dir = TempDir::new("lexical-tail-restart");
    let settings = config(dir.path(), true);
    let node = start(&settings).unwrap();
    create(&node);
    call(
        &node,
        "PUT",
        "/lexical/_doc/a",
        Some(json!({"text":"durable brown fox"})),
    );
    for id in ["replace", "delete"] {
        call(
            &node,
            "PUT",
            &format!("/lexical/_doc/{id}"),
            Some(json!({"text":"old source"})),
        );
    }
    call(
        &node,
        "PUT",
        "/lexical/_doc/replace",
        Some(json!({"text":"durable replacement"})),
    );
    call(&node, "DELETE", "/lexical/_doc/delete", None);
    assert_eq!(ids(&eventually(&node, &["a", "replace"])), ["a", "replace"]);
    node.crash();
    let node = start(&settings).unwrap();
    let first = support::request(
        node.addr(),
        "POST",
        "/lexical/_search",
        Some(br#"{"query":{"match_all":{}}}"#),
    );
    assert_eq!(first.status, 503, "{}", first.text());
    let first: Value = serde_json::from_str(&first.text()).unwrap();
    assert_eq!(
        first["error"]["root_cause"][0]["type"],
        "shard_behind_exception"
    );
    let got = call(&node, "GET", "/lexical/_doc/a", None);
    assert_eq!(got["_source"]["text"], "durable brown fox");
    let replaced = call(&node, "GET", "/lexical/_doc/replace", None);
    assert_eq!(replaced["_source"]["text"], "durable replacement");
    let deleted = support::request(node.addr(), "GET", "/lexical/_doc/delete", None);
    assert_eq!(deleted.status, 404, "{}", deleted.text());
    let deleted: Value = serde_json::from_str(&deleted.text()).unwrap();
    assert_eq!(deleted["found"], false);
    call(&node, "POST", "/lexical/_refresh", None);
    assert_eq!(
        ids(&search(&node, json!({"match_all":{}}))),
        ["a", "replace"]
    );
    assert_eq!(
        ids(&search(&node, json!({"match_phrase":{"text":"brown fox"}}))),
        ["a"]
    );
}

// docs/specs/lexical-pre-refresh AC-3
#[test]
#[ignore = "slow"]
fn lexical_tail_search_requires_authentication_and_the_index_permission() {
    let dir = TempDir::new("lexical-tail-auth");
    let mut settings = config(dir.path(), true);
    settings.security = true;
    settings.security_admin = Some(("admin".into(), bcrypt::hash("Adm1n!Password", 4).unwrap()));
    let node = start(&settings).unwrap();
    let send = |who: Option<&str>, method, path, body: Option<Value>| {
        let body = body.map(|v| v.to_string());
        support::request_as(
            node.addr(),
            method,
            path,
            body.as_deref().map(str::as_bytes),
            who,
        )
    };
    let admin = Some("admin:Adm1n!Password");
    for (path, body) in [
        (
            "/lexical",
            json!({"settings":{"refresh_interval":"-1"},"mappings":{"properties":{"text":{"type":"text"}}}}),
        ),
        (
            "/_plugins/_security/api/internalusers/u",
            json!({"password":"Zz9!longEnough"}),
        ),
        (
            "/_plugins/_security/api/roles/other",
            json!({"cluster_permissions":[],"index_permissions":[{"index_patterns":["other"],"allowed_actions":["read"]}]}),
        ),
        (
            "/_plugins/_security/api/rolesmapping/other",
            json!({"users":["u"]}),
        ),
        ("/lexical/_doc/secret", json!({"text":"private brown fox"})),
    ] {
        let reply = send(admin, "PUT", path, Some(body));
        assert!(
            reply.status < 300,
            "{path}: {} {}",
            reply.status,
            reply.text()
        );
    }
    // Ensure the protected source is actually searchable from the tail first.
    let query = json!({"query":{"match_phrase":{"text":"brown fox"}}});
    let started = Instant::now();
    loop {
        let reply = send(admin, "POST", "/lexical/_search", Some(query.clone()));
        assert_eq!(reply.status, 200, "{}", reply.text());
        let result: Value = serde_json::from_str(&reply.text()).unwrap();
        if ids(&result) == ["secret"] {
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{result}");
        std::thread::sleep(Duration::from_millis(10));
    }
    for (who, expected) in [(None, 401), (Some("u:Zz9!longEnough"), 403)] {
        let reply = send(who, "POST", "/lexical/_search", Some(query.clone()));
        assert_eq!(reply.status, expected, "{}", reply.text());
        assert!(!reply.text().contains("private brown fox"));
    }
}
