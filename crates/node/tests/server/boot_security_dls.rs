//! docs/specs/security-complete slice 8a: document-level security on a
//! booted node: a role's `dls` query narrows `_search` and `_count`, and
//! every route that cannot carry the filter is refused.

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

const ADMIN: &str = "admin:Adm1n!Password";
pub(super) const USER: &str = "u:Zz9!longEnough";
const API: &str = "/_plugins/_security/api";

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let hash = bcrypt::hash("Adm1n!Password", 4).expect("hash");
    let lookup = |key: &str| match key {
        "OSS_SECURITY_ADMIN_USER" => Some("admin".to_owned()),
        "OSS_SECURITY_ADMIN_HASH" => Some(hash.clone()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some(crate::spare_addr().to_owned()),
        _ => None,
    };
    start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts")
}

pub(super) fn send(
    n: &Node,
    who: &str,
    method: &str,
    target: &str,
    body: Option<&str>,
) -> (u16, String) {
    let r = support::request_as(n.addr(), method, target, body.map(str::as_bytes), Some(who));
    (r.status, r.text())
}

pub(crate) fn admin(n: &Node, method: &str, target: &str, body: Option<&str>) -> (u16, String) {
    send(n, ADMIN, method, target, body)
}

/// A node with index `docs` holding three documents (two owned by `u`, one
/// by `v`), user `u`, and role `r` made from `role`.
pub(crate) fn node_with(dir: &TempDir, role: &str) -> Node {
    let n = boot(dir.path());
    let put = |path: &str, body: &str| {
        let r = admin(&n, "PUT", &format!("{API}/{path}"), Some(body));
        assert!(r.0 == 200 || r.0 == 201, "{path}: {r:?}");
    };
    put("internalusers/u", r#"{"password":"Zz9!longEnough"}"#);
    put("roles/r", role);
    put("rolesmapping/r", r#"{"users":["u"]}"#);
    let mapping = r#"{"mappings":{"properties":{"owner":{"type":"keyword"},"kind":{"type":"keyword"},"n":{"type":"integer"},"secret":{"type":"keyword"}}}}"#;
    assert_eq!(admin(&n, "PUT", "/docs", Some(mapping)).0, 200);
    for (id, owner, kind, count) in [("1", "u", "a", 1), ("2", "u", "b", 2), ("3", "v", "a", 4)] {
        let body = format!(r#"{{"owner":"{owner}","kind":"{kind}","n":{count},"secret":"s{id}"}}"#);
        let r = admin(
            &n,
            "PUT",
            &format!("/docs/_doc/{id}?refresh=true"),
            Some(&body),
        );
        assert_eq!(r.0, 201, "{r:?}");
    }
    n
}

pub(super) const OWNED: &str = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
    "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"}]}"#;

pub(super) fn total(body: &str) -> u64 {
    let v: serde_json::Value = serde_json::from_str(body).expect("json");
    v["hits"]["total"]["value"].as_u64().expect("total")
}

// docs/specs/security-complete AC-39
#[test]
fn a_dls_role_sees_only_matching_documents_through_search_and_count() {
    let dir = TempDir::new("boot-dls");
    let n = node_with(&dir, OWNED);
    let all = send(
        &n,
        USER,
        "POST",
        "/docs/_search",
        Some(r#"{"track_total_hits":true}"#),
    );
    assert_eq!(all.0, 200, "{all:?}");
    assert_eq!(total(&all.1), 2, "{all:?}");
    assert!(!all.1.contains(r#""owner":"v""#), "{all:?}");
    // The caller's own query narrows further, never widens.
    let own = send(
        &n,
        USER,
        "POST",
        "/docs/_search",
        Some(r#"{"track_total_hits":true,"query":{"term":{"owner":"v"}}}"#),
    );
    assert_eq!(total(&own.1), 0, "{own:?}");
    let narrowed = send(
        &n,
        USER,
        "POST",
        "/docs/_search",
        Some(r#"{"track_total_hits":true,"query":{"term":{"kind":"a"}}}"#),
    );
    assert_eq!(total(&narrowed.1), 1, "{narrowed:?}");
    // The query-string form is a query too.
    let q = send(
        &n,
        USER,
        "GET",
        "/docs/_search?q=owner:v&track_total_hits=true",
        None,
    );
    assert_eq!(total(&q.1), 0, "{q:?}");
    let count = send(&n, USER, "POST", "/docs/_count", Some("{}"));
    assert_eq!(count.0, 200, "{count:?}");
    assert!(count.1.contains(r#""count":2"#), "{count:?}");
    // `_cat/count` is narrowed as `_count` is, and refused off the grant.
    let cat = send(&n, USER, "GET", "/_cat/count/docs?h=count", None);
    assert_eq!((cat.0, cat.1.as_str()), (200, "2\n"), "{cat:?}");
    let ungranted = send(&n, USER, "GET", "/_cat/count/other?h=count", None);
    assert_eq!(ungranted.0, 403, "{ungranted:?}");
    // `_explain` cannot protect its corpus statistics under DLS and is refused.
    let kind_a = Some(r#"{"query":{"term":{"kind":"a"}}}"#);
    for id in ["1", "3"] {
        let reply = send(&n, USER, "POST", &format!("/docs/_explain/{id}"), kind_a);
        assert_eq!(reply.0, 403, "{reply:?}");
        assert!(!reply.1.contains("explanation"), "{reply:?}");
    }
    // `_termvectors` likewise: a hidden document is not found, and an index
    // off the grant is refused.
    let seen = send(
        &n,
        USER,
        "GET",
        "/docs/_termvectors/1?field_statistics=false&term_statistics=false",
        None,
    );
    assert_eq!(seen.0, 200, "{seen:?}");
    assert!(seen.1.contains(r#""found":true"#), "{seen:?}");
    let hidden = send(
        &n,
        USER,
        "GET",
        "/docs/_termvectors/3?field_statistics=false&term_statistics=false",
        None,
    );
    assert_eq!(hidden.0, 200, "{hidden:?}");
    assert!(hidden.1.contains(r#""found":false"#), "{hidden:?}");
    assert!(!hidden.1.contains("term_vectors"), "{hidden:?}");
    let ungranted = send(&n, USER, "GET", "/other/_termvectors/1", None);
    assert_eq!(ungranted.0, 403, "{ungranted:?}");
    // docs/specs/mtermvectors AC-7: `_mtermvectors` holds every item to the
    // path's index under its view, and needs a path index.
    let multi = send(
        &n,
        USER,
        "POST",
        "/docs/_mtermvectors",
        Some(
            r#"{"parameters":{"field_statistics":false,"term_statistics":false},"docs":[{"_id":"1"},{"_id":"3"},{"_index":"other","_id":"1"}]}"#,
        ),
    );
    assert_eq!(multi.0, 200, "{multi:?}");
    let v: serde_json::Value = serde_json::from_str(&multi.1).expect("json");
    assert_eq!(v["docs"][0]["found"], true, "{multi:?}");
    assert_eq!(v["docs"][1]["found"], false, "{multi:?}");
    assert_eq!(
        v["docs"][2]["error"]["type"], "security_exception",
        "{multi:?}"
    );
    assert!(v["docs"][2].get("term_vectors").is_none(), "{multi:?}");
    let pathless = send(
        &n,
        USER,
        "POST",
        "/_mtermvectors",
        Some(r#"{"docs":[{"_index":"docs","_id":"1"}]}"#),
    );
    assert_eq!(pathless.0, 403, "{pathless:?}");
    let pathless = admin(
        &n,
        "POST",
        "/_mtermvectors",
        Some(r#"{"docs":[{"_index":"docs","_id":"1"}]}"#),
    );
    assert_eq!(pathless.0, 403, "{pathless:?}");
    assert!(
        pathless.1.contains("names its index in the path"),
        "{pathless:?}"
    );
    // Nobody else's view changes.
    let admin_all = admin(
        &n,
        "POST",
        "/docs/_search",
        Some(r#"{"track_total_hits":true}"#),
    );
    assert_eq!(total(&admin_all.1), 3, "{admin_all:?}");
}

// docs/specs/security-complete AC-39
#[test]
fn aggregations_see_only_allowed_documents() {
    let dir = TempDir::new("boot-dls-aggs");
    let n = node_with(&dir, OWNED);
    let r = send(
        &n,
        USER,
        "POST",
        "/docs/_search",
        Some(r#"{"size":0,"aggs":{"s":{"sum":{"field":"n"}}}}"#),
    );
    assert_eq!(r.0, 200, "{r:?}");
    assert!(r.1.contains(r#""value":3.0"#), "{r:?}");
    let all = admin(
        &n,
        "POST",
        "/docs/_search",
        Some(r#"{"size":0,"aggs":{"s":{"sum":{"field":"n"}}}}"#),
    );
    assert!(all.1.contains(r#""value":7.0"#), "{all:?}");
}

// docs/specs/security-complete AC-41
#[test]
fn a_dls_identity_is_refused_the_routes_that_cannot_carry_the_filter() {
    let dir = TempDir::new("boot-dls-refused");
    let n = node_with(&dir, OWNED);
    for (method, target, body) in [
        ("GET", "/docs/_doc/3", None),
        ("GET", "/docs/_source/3", None),
        ("POST", "/_search", Some("{}")),
        ("POST", "/_msearch", Some("{}\n{}\n")),
        ("POST", "/docs/_search/template", Some(r#"{"source":{}}"#)),
        ("POST", "/docs/_delete_by_query", Some("{}")),
        ("GET", "/docs/_search_shards", None),
        ("GET", "/_search_shards", None),
        // The suggester reads terms of documents the filter hides.
        (
            "POST",
            "/docs/_search",
            Some(r#"{"suggest":{"s":{"text":"s3","term":{"field":"secret"}}}}"#),
        ),
    ] {
        let r = send(&n, USER, method, target, body);
        assert_eq!(r.0, 403, "{method} {target}: {r:?}");
    }
}

// docs/specs/security-complete AC-41
#[test]
fn an_unrestricted_identity_is_unchanged_and_an_include_list_shows_only_its_fields() {
    let dir = TempDir::new("boot-dls-plain");
    let plain =
        r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"]}]}"#;
    let n = node_with(&dir, plain);
    let r = send(
        &n,
        USER,
        "POST",
        "/docs/_search",
        Some(r#"{"track_total_hits":true}"#),
    );
    assert_eq!(total(&r.1), 3, "{r:?}");
    assert_eq!(send(&n, USER, "GET", "/docs/_doc/3", None).0, 200);
    // The shard listing is its own action, as in stock: `read` lacks it,
    // and a grant of it holds its indices only.
    assert_eq!(send(&n, USER, "GET", "/docs/_search_shards", None).0, 403);
    let listing = r#"{"index_permissions":[{"index_patterns":["docs*"],
        "allowed_actions":["read","indices:admin/shards/search_shards"]}]}"#;
    assert_eq!(
        admin(&n, "PUT", &format!("{API}/roles/r"), Some(listing)).0,
        200
    );
    let shards = send(&n, USER, "GET", "/docs/_search_shards", None);
    assert_eq!(shards.0, 200, "{shards:?}");
    assert_eq!(send(&n, USER, "GET", "/other/_search_shards", None).0, 403);
    let fls = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
        "dls":"{\"match_all\":{}}","fls":["kind"]}]}"#;
    assert_eq!(
        admin(&n, "PUT", &format!("{API}/roles/r"), Some(fls)).0,
        200
    );
    // An include list shows its fields (security-parity slice 5), with the dls it carries.
    let r = send(&n, USER, "POST", "/docs/_search", Some("{}"));
    assert_eq!(r.0, 200, "{r:?}");
    assert!(!r.1.contains("owner") && !r.1.contains("secret"), "{r:?}");
}

// docs/specs/security-complete AC-40
#[test]
fn an_unparseable_dls_refuses_the_read() {
    let dir = TempDir::new("boot-dls-bad");
    let bad = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
        "dls":"{\"term\":{\"owner\":\"${user.attrs.x}\"}}"}]}"#;
    let n = node_with(&dir, bad);
    let r = send(&n, USER, "POST", "/docs/_search", Some("{}"));
    assert_eq!(r.0, 403, "{r:?}");
}

#[test]
fn count_preserves_the_resolved_index_document_scope() {
    let dir = TempDir::new("boot-dls-count-alias");
    let n = node_with(&dir, OWNED);
    let alias = admin(&n, "PUT", "/docs/_alias/docs-read", None);
    assert_eq!(alias.0, 200, "{alias:?}");
    for path in [
        "/docs/_count",
        "/docs-read/_count",
        "/docs-read/_count?terminate_after=20",
    ] {
        let reply = send(&n, USER, "GET", path, None);
        assert_eq!(reply.0, 200, "{path}: {reply:?}");
        let body: serde_json::Value = serde_json::from_str(&reply.1).expect("JSON");
        assert_eq!(body["count"], 2, "{path}: {body}");
    }
}
