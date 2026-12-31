//! Real alias resolution must not expose ungranted members through multi-get.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;
use serde_json::{Value, json};

use crate::support;

const ADMIN: &str = "admin:Adm1n!Password";
const USER: &str = "u:Zz9!longEnough";
const API: &str = "/_plugins/_security/api";

fn call(node: &Node, who: &str, method: &str, path: &str, body: &Value) -> support::Reply {
    support::request_as(
        node.addr(),
        method,
        path,
        Some(body.to_string().as_bytes()),
        Some(who),
    )
}

fn put(node: &Node, path: &str, body: &Value) {
    let got = call(node, ADMIN, "PUT", path, body);
    assert!(matches!(got.status, 200 | 201), "{path}: {}", got.text());
}

fn role(names: &[&str]) -> Value {
    json!({"index_permissions":[{"index_patterns":names,"allowed_actions":["indices:data/read/mget"]}]})
}

fn boot(dir: &TempDir) -> Node {
    let root = dir.path().display().to_string();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_NODE_ID" => Some("n1".into()),
        "OSS_STORE" => Some("fs".into()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_SECURITY_ADMIN_USER" => Some("admin".into()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_SECURITY_BCRYPT_COST" => Some("4".into()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().into()),
        _ => None,
    })
    .expect("config");
    let node = start(&config).expect("node");
    put(
        &node,
        &format!("{API}/internalusers/u"),
        &json!({"password":"Zz9!longEnough"}),
    );
    put(
        &node,
        &format!("{API}/roles/r"),
        &role(&["docs", "docs_alias", "mixed_alias"]),
    );
    put(
        &node,
        &format!("{API}/rolesmapping/r"),
        &json!({"users":["u"]}),
    );
    for name in ["docs", "vault-a", "vault-b"] {
        put(&node, &format!("/{name}"), &json!({}));
    }
    put(&node, "/docs/_doc/1", &json!({"n":1}));
    let got = call(
        &node,
        ADMIN,
        "POST",
        "/_aliases",
        &json!({"actions":[
            {"add":{"index":"docs","alias":"docs_alias"}},
            {"add":{"index":"vault-a","alias":"mixed_alias"}},
            {"add":{"index":"vault-b","alias":"mixed_alias"}}
        ]}),
    );
    assert_eq!(got.status, 200, "{}", got.text());
    node
}

// docs/specs/security-multi-get AC-3
#[test]
#[ignore = "slow"]
fn a_multi_get_alias_and_its_target_need_permission_together() {
    let dir = TempDir::new("mget-alias-security");
    let node = boot(&dir);
    let body = json!({"ids":["1"]});
    let got = call(&node, USER, "POST", "/docs_alias/_mget", &body);
    assert_eq!(got.status, 200, "{}", got.text());
    let value: Value = serde_json::from_str(&got.text()).expect("json");
    assert_eq!(value["docs"][0]["_index"], "docs");
    assert_eq!(value["docs"][0]["_source"], json!({"n":1}));
    for names in [&["docs_alias"][..], &["docs"][..]] {
        put(&node, &format!("{API}/roles/r"), &role(names));
        let got = call(&node, USER, "POST", "/docs_alias/_mget", &body);
        assert_eq!(got.status, 403, "{}", got.text());
        assert!(!got.text().contains("_source"));
    }
}

// docs/specs/security-multi-get AC-3
#[test]
#[ignore = "slow"]
fn an_unverifiable_alias_cannot_disclose_members_or_release_a_partial_batch() {
    let dir = TempDir::new("mget-ambiguous-security");
    let node = boot(&dir);
    for body in [
        json!({"docs":[{"_index":"mixed_alias","_id":"1"}]}),
        json!({"docs":[{"_index":"docs","_id":"1"},{"_index":"mixed_alias","_id":"1"}]}),
        json!({"docs":[{"_index":"mixed_alias","_id":"1"},{"_index":"docs","_id":"1"}]}),
    ] {
        let got = call(&node, USER, "POST", "/_mget?refresh=true", &body);
        assert_eq!(got.status, 501, "{}", got.text());
        for forbidden in ["vault-a", "vault-b", "_source"] {
            assert!(!got.text().contains(forbidden), "{}", got.text());
        }
    }
}
