//! docs/specs/security-parity slice 15: with tenancy on, each tenant's saved
//! objects live in its own index and no other tenant or the global namespace
//! sees them (ADR 0180).

use serde_json::Value;

use super::boot_security_dls::{USER, admin};
use super::boot_security_tenants::{node, with};
use oss_node::boot::Node;
use oss_testkit::TempDir;

fn tenancy_on() -> &'static str {
    r#"{"persistent":{"serverless.security.multitenancy.enabled":true}}"#
}

/// A node with the shared `.kibana` index and tenancy on.
fn isolated(dir: &TempDir) -> Node {
    let n = node(dir);
    let mapping = r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#;
    assert_eq!(admin(&n, "PUT", "/.kibana", Some(mapping)).0, 200);
    let on = admin(&n, "PUT", "/_cluster/settings", Some(tenancy_on()));
    assert_eq!(on.0, 200, "{on:?}");
    n
}

fn found(reply: &(u16, String)) -> bool {
    serde_json::from_str::<Value>(&reply.1)
        .map(|v| v["found"] == true)
        .unwrap_or(false)
}

#[test]
fn a_tenants_objects_are_its_own() {
    let dir = TempDir::new("tenant-isolation");
    let n = isolated(&dir);
    let wrote = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/1",
        &["team-a"],
        Some(r#"{"a":1}"#),
    );
    assert_eq!(wrote.0, 201, "{wrote:?}");
    let read = with(&n, USER, "GET", "/.kibana/_doc/1", &["team-a"], None);
    assert!(found(&read), "{read:?}");
    // another tenant, the global namespace and the shared index do not see it
    let other = with(&n, USER, "GET", "/.kibana/_doc/1", &["team-b"], None);
    assert_eq!(other.0, 404, "{other:?}");
    let global = with(&n, USER, "GET", "/.kibana/_doc/1", &["global"], None);
    assert_eq!(global.0, 404, "{global:?}");
    assert_eq!(admin(&n, "GET", "/.kibana/_doc/1", None).0, 404);
    // a read-only tenant cannot write
    let refused = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/2",
        &["team-b"],
        Some(r#"{"a":2}"#),
    );
    assert_eq!(refused.0, 403, "{refused:?}");
    // the tenant's index exists under its derived name and holds the document
    let cat = admin(&n, "GET", "/_cat/indices/.kibana_*?format=json", None);
    assert!(cat.1.contains("teama"), "{cat:?}");
}

#[test]
fn bulk_and_mget_bodies_read_the_same_namespace() {
    let dir = TempDir::new("tenant-bodies");
    let n = isolated(&dir);
    let bulk = "{\"index\":{\"_index\":\".kibana\",\"_id\":\"3\"}}\n{\"a\":3}\n";
    let done = with(
        &n,
        USER,
        "POST",
        "/_bulk?refresh=true",
        &["team-a"],
        Some(bulk),
    );
    assert_eq!(done.0, 200, "{done:?}");
    assert!(done.1.contains("\"errors\":false"), "{done:?}");
    let mget = r#"{"docs":[{"_index":".kibana","_id":"3"}]}"#;
    let mine = with(&n, USER, "POST", "/_mget", &["team-a"], Some(mget));
    assert!(mine.1.contains("\"found\":true"), "{mine:?}");
    let theirs = with(&n, USER, "POST", "/_mget", &["team-b"], Some(mget));
    assert!(!theirs.1.contains("\"found\":true"), "{theirs:?}");
    assert_eq!(admin(&n, "GET", "/.kibana/_doc/3", None).0, 404);
}

#[test]
fn another_tenants_index_and_unlisted_routes_are_refused() {
    let dir = TempDir::new("tenant-refusals");
    let n = isolated(&dir);
    for (method, path) in [
        ("GET", "/.kibana_1234_teamb/_search"),
        ("GET", "/.kibana_x/_search"),
        ("PUT", "/.kibana/_settings"),
        ("POST", "/.kibana/_pit?keep_alive=1m"),
        ("GET", "/.kibana,.kibana_9_x/_search"),
    ] {
        let r = with(
            &n,
            "admin:Adm1n!Password",
            method,
            path,
            &["team-a"],
            Some("{}"),
        );
        assert_eq!(r.0, 501, "{method} {path}: {r:?}");
    }
}
