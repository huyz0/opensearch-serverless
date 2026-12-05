//! docs/specs/security-complete slice 10: the tenant a request names is
//! checked against the caller's roles. Only the shared global namespace is
//! served; a read-only selection refuses all index writes.

use super::boot_security_dls::{USER, admin, node_with};
use crate::support;
use oss_node::boot::Node;
use oss_testkit::TempDir;

const API: &str = "/_plugins/_security/api";
const ROLE: &str = r#"{"index_permissions":[{"index_patterns":["docs*",".kibana*"],"allowed_actions":["indices_all"]},
        {"index_patterns":["*"],"allowed_actions":["indices:data/write/*"]}],
    "cluster_permissions":["indices:data/write/bulk"],
    "tenant_permissions":[
        {"tenant_patterns":["team-a"],"allowed_actions":["kibana_all_write"]},
        {"tenant_patterns":["team-b","global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#;

pub(super) fn node(dir: &TempDir) -> Node {
    let n = node_with(dir, ROLE);
    for t in ["team-a", "team-b", "tmp"] {
        let r = admin(&n, "PUT", &format!("{API}/tenants/{t}"), Some("{}"));
        assert!(r.0 == 200 || r.0 == 201, "{t}: {r:?}");
    }
    assert_eq!(
        admin(&n, "DELETE", &format!("{API}/tenants/tmp"), None).0,
        200
    );
    let mapping = r#"{"mappings":{"properties":{"a":{"type":"integer"}}}}"#;
    assert_eq!(admin(&n, "PUT", "/.kibana_1", Some(mapping)).0, 200);
    n
}

pub(super) fn with(
    n: &Node,
    who: &str,
    method: &str,
    target: &str,
    tenant: &[&str],
    body: Option<&str>,
) -> (u16, String) {
    let headers: Vec<(&str, &str)> = tenant.iter().map(|t| ("securitytenant", *t)).collect();
    let r = support::request_with(
        n.addr(),
        method,
        target,
        body.map(str::as_bytes),
        Some(who),
        &headers,
    );
    (r.status, r.text())
}

const ADMIN: &str = "admin:Adm1n!Password";

// docs/specs/security-complete AC-55
#[test]
fn global_tenants_are_served_and_nonisolated_tenants_are_refused() {
    let dir = TempDir::new("boot-tenant-ok");
    let n = node(&dir);
    for t in ["", "global", "__global__", "global_tenant"] {
        let r = with(&n, USER, "POST", "/docs/_count", &[t], Some("{}"));
        assert_eq!(r.0, 200, "{t:?}: {r:?}");
    }
    for t in ["private", "__user__", "team-a", "team-b"] {
        let r = with(&n, USER, "POST", "/docs/_count", &[t], Some("{}"));
        assert_eq!(r.0, 501, "{t:?}: {r:?}");
    }
}

// docs/specs/security-complete AC-55
#[test]
fn a_tenant_outside_the_set_is_refused_everywhere() {
    let dir = TempDir::new("boot-tenant-refused");
    let n = node(&dir);
    for t in ["nope", "team-c", "Global", "tmp", "u2", "admin_tenant"] {
        for target in [
            "/docs/_count",
            "/_plugins/_security/authinfo",
            "/_plugins/_alerting/monitors/_search",
            "/no/such/path",
        ] {
            let r = with(&n, USER, "GET", target, &[t], None);
            assert_eq!(r.0, 403, "{t} {target}: {r:?}");
        }
    }
    // A deleted tenant is refused to the administrator too.
    assert_eq!(
        with(&n, ADMIN, "GET", "/docs/_count", &["tmp"], None).0,
        403
    );
    assert_eq!(
        with(&n, ADMIN, "GET", "/docs/_count", &["team-b"], None).0,
        501
    );
}

// docs/specs/security-complete AC-56
#[test]
fn malformed_tenant_requests_are_refused() {
    let dir = TempDir::new("boot-tenant-malformed");
    let n = node(&dir);
    let long = "a".repeat(257);
    for headers in [&["team-a", "team-a"][..], &[long.as_str()][..]] {
        let r = with(&n, USER, "GET", "/docs/_count", headers, None);
        assert_eq!(r.0, 400, "{headers:?}: {r:?}");
    }
    // An unrouted path and a bad login are decided before the tenant is read.
    assert_eq!(
        with(&n, "u:wrong", "GET", "/docs/_count", &["team-a"], None).0,
        401
    );
}

// docs/specs/security-complete AC-57
#[test]
fn authinfo_echoes_the_requested_tenant() {
    let dir = TempDir::new("boot-tenant-authinfo");
    let n = node(&dir);
    let path = "/_plugins/_security/authinfo";
    let r = with(&n, USER, "GET", path, &["global"], None);
    assert_eq!(r.0, 200, "{r:?}");
    let v: serde_json::Value = serde_json::from_str(&r.1).expect("json");
    assert_eq!(v["user_requested_tenant"], "global");
    assert!(
        v["user"]
            .as_str()
            .expect("label")
            .contains("requestedTenant=global")
    );
    let none: serde_json::Value =
        serde_json::from_str(&with(&n, USER, "GET", path, &[], None).1).expect("json");
    assert!(none["user_requested_tenant"].is_null());
}

// docs/specs/security-complete AC-57
#[test]
fn a_request_without_a_tenant_is_unchanged() {
    let dir = TempDir::new("boot-tenant-none");
    let n = node(&dir);
    assert_eq!(
        with(&n, USER, "POST", "/docs/_count", &[], Some("{}")).0,
        200
    );
    let r = with(&n, USER, "PUT", "/.kibana_1/_doc/0", &[], Some("{}"));
    assert_eq!(r.0, 201, "{r:?}");
}

// docs/specs/security-complete AC-58
#[test]
fn a_read_only_global_tenant_refuses_index_writes() {
    let dir = TempDir::new("boot-tenant-readonly");
    let n = node(&dir);
    let doc = Some(r#"{"a":1}"#);
    assert_eq!(with(&n, USER, "PUT", "/.kibana_1/_doc/1", &[], doc).0, 201);
    for (method, target, body) in [
        ("PUT", "/.kibana_1/_doc/2", doc),
        ("POST", "/.kibana_1/_doc", doc),
        ("POST", "/.kibana_1/_update/1", Some(r#"{"doc":{"a":2}}"#)),
        ("DELETE", "/.kibana_1/_doc/1", None),
        (
            "POST",
            "/.kib*/_delete_by_query",
            Some(r#"{"query":{"match_all":{}}}"#),
        ),
        ("PUT", "/a,.kibana_1/_settings", Some(r#"{"index":{}}"#)),
        (
            "POST",
            "/_bulk",
            Some("{\"index\":{\"_index\":\".kibana_1\"}}\n{\"a\":1}\n"),
        ),
    ] {
        let r = with(&n, USER, method, target, &["global"], body);
        assert_eq!(r.0, 403, "{method} {target}: {r:?}");
    }
    // Reads stay reads under any verb. All index writes are refused.
    for (method, target) in [
        ("POST", "/.kibana_1/_search"),
        ("GET", "/.kibana_1/_doc/1"),
        ("POST", "/.kibana_1/_count"),
    ] {
        let r = with(&n, USER, method, target, &["global"], Some("{}"));
        assert_eq!(r.0, 200, "{method} {target}: {r:?}");
    }
    assert_eq!(
        with(
            &n,
            USER,
            "PUT",
            "/docs/_doc/9?refresh=true",
            &["global"],
            doc
        )
        .0,
        403
    );
    for (method, path, body) in [
        ("GET", "/docs", None),
        ("GET", "/docs/_mapping", None),
        (
            "POST",
            "/docs/_analyze",
            Some(r#"{"analyzer":"standard","text":"hello world"}"#),
        ),
        (
            "POST",
            "/docs/_validate/query",
            Some(r#"{"query":{"match_all":{}}}"#),
        ),
    ] {
        let r = with(&n, USER, method, path, &["global"], body);
        assert_eq!(r.0, 200, "{method} {path}: {r:?}");
    }
    // A request without a selection retains its normal index permissions.
    let bulk = "{\"index\":{\"_index\":\".kibana_1\"}}\n{\"a\":1}\n";
    assert_eq!(with(&n, USER, "POST", "/_bulk", &[], Some(bulk)).0, 200);
}
