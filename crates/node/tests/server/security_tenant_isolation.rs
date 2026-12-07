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

#[test]
fn the_capability_answers_follow_the_cluster_setting() {
    let dir = TempDir::new("tenant-capability");
    let n = node(&dir);
    let off = admin(&n, "GET", "/_plugins/_security/api/tenancy/config", None);
    assert!(off.1.contains("\"multitenancy_enabled\":false"), "{off:?}");
    let body = r#"{"persistent":{"serverless.security.multitenancy.enabled":true}}"#;
    assert_eq!(admin(&n, "PUT", "/_cluster/settings", Some(body)).0, 200);
    let on = admin(&n, "GET", "/_plugins/_security/api/tenancy/config", None);
    assert!(on.1.contains("\"multitenancy_enabled\":true"), "{on:?}");
    assert!(on.1.contains("\"private_tenant_enabled\":true"), "{on:?}");
    let info = with(
        &n,
        USER,
        "GET",
        "/_plugins/_security/dashboardsinfo",
        &[],
        None,
    );
    assert!(
        info.1.contains("\"opensearch_dashboards_mt_enabled\":true"),
        "{info:?}"
    );
}

#[test]
fn two_tenants_whose_names_collide_never_share_an_index() {
    let dir = TempDir::new("tenant-collision");
    let n = node(&dir);
    let admin_put = |path: &str, body: &str| {
        let r = admin(&n, "PUT", path, Some(body));
        assert!(r.0 == 200 || r.0 == 201, "{path}: {r:?}");
    };
    // "x-_y" and "x.@y" share a Java hash and a sanitised suffix.
    let role = r#"{"index_permissions":[{"index_patterns":[".kibana*"],"allowed_actions":["indices_all"]}],
        "tenant_permissions":[{"tenant_patterns":["x-_y","x.@y"],"allowed_actions":["kibana_all_write"]}]}"#;
    admin_put("/_plugins/_security/api/roles/dash", role);
    admin_put("/_plugins/_security/api/tenants/x-_y", "{}");
    admin_put("/_plugins/_security/api/tenants/x.@y", "{}");
    admin_put(
        "/_plugins/_security/api/rolesmapping/dash",
        r#"{"users":["u"]}"#,
    );
    admin_put(
        "/.kibana",
        r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#,
    );
    let on = admin(&n, "PUT", "/_cluster/settings", Some(tenancy_on()));
    assert_eq!(on.0, 200, "{on:?}");
    let first = with(
        &n,
        USER,
        "PUT",
        "/.kibana/_doc/1",
        &["x-_y"],
        Some(r#"{"a":1}"#),
    );
    assert_eq!(first.0, 201, "{first:?}");
    for method in ["GET", "PUT"] {
        let body = (method == "PUT").then_some(r#"{"a":2}"#);
        let clash = with(&n, USER, method, "/.kibana/_doc/1", &["x.@y"], body);
        assert_eq!(clash.0, 409, "{method}: {clash:?}");
    }
}
