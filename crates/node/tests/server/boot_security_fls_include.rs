//! docs/specs/security-parity slice 5: field-level security by include list,
//! patterns and union across permissions on a booted node.

use super::boot_security_dls::{USER, admin, node_with, send, total};
use oss_testkit::TempDir;

fn role(perms: &[&str]) -> String {
    let each: Vec<String> = perms
        .iter()
        .map(|fls| {
            format!(r#"{{"index_patterns":["docs*"],"allowed_actions":["read"],"fls":{fls}}}"#)
        })
        .collect();
    format!(r#"{{"index_permissions":[{}]}}"#, each.join(","))
}

fn search(n: &oss_node::boot::Node, body: &str) -> (u16, String) {
    send(n, USER, "POST", "/docs/_search", Some(body))
}

// docs/specs/security-parity AC-5.4
#[test]
fn an_include_list_shows_only_its_fields_and_the_caller_cannot_widen_it() {
    let dir = TempDir::new("boot-fls-inc");
    let n = node_with(&dir, &role(&[r#"["owner","n"]"#]));
    let r = search(&n, r#"{"track_total_hits":true}"#);
    assert_eq!(r.0, 200, "{r:?}");
    assert_eq!(total(&r.1), 3, "{r:?}");
    assert!(
        r.1.contains(r#""owner":"u""#) && !r.1.contains("secret"),
        "{r:?}"
    );
    // A request source filter narrows within the view, never beyond it.
    let own = search(&n, r#"{"_source":["owner"]}"#);
    assert_eq!(own.0, 200, "{own:?}");
    assert!(
        own.1.contains("owner") && !own.1.contains(r#""n":"#),
        "{own:?}"
    );
    let all = search(&n, r#"{"_source":true}"#);
    assert!(!all.1.contains("secret"), "{all:?}");
    let admin_view = admin(&n, "POST", "/docs/_search", Some("{}"));
    assert!(admin_view.1.contains(r#""secret":"s1""#), "{admin_view:?}");
}

// docs/specs/security-parity AC-5.5
#[test]
fn a_request_naming_a_field_the_view_does_not_show_is_refused() {
    let dir = TempDir::new("boot-fls-inc-refs");
    let n = node_with(&dir, &role(&[r#"["owner","n"]"#]));
    for body in [
        r#"{"query":{"term":{"secret":"s1"}}}"#,
        r#"{"query":{"exists":{"field":"secret"}}}"#,
        r#"{"sort":[{"secret":"asc"}]}"#,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"secret"}}}}"#,
        r#"{"query":{"wildcard":{"sec*":"s1"}}}"#,
        r#"{"_source":["owner","secret"]}"#,
        r#"{"aggs":{"a":{"top_hits":{}}}}"#,
        r#"{"docvalue_fields":["owner"]}"#,
    ] {
        let r = search(&n, body);
        assert_eq!(r.0, 403, "{body}: {r:?}");
        assert!(!r.1.contains(r#""s1""#), "{body}: {r:?}");
    }
    let q = send(&n, USER, "GET", "/docs/_search?q=s1", None);
    assert_eq!(q.0, 403, "{q:?}");
    let count = send(
        &n,
        USER,
        "POST",
        "/docs/_count",
        Some(r#"{"query":{"term":{"secret":"s1"}}}"#),
    );
    assert_eq!(count.0, 403, "{count:?}");
    // A request on a shown field is served.
    let ok = search(
        &n,
        r#"{"query":{"term":{"owner":"u"}},"sort":[{"n":"asc"}]}"#,
    );
    assert_eq!(ok.0, 200, "{ok:?}");
    let counted = send(&n, USER, "POST", "/docs/_count", Some("{}"));
    assert_eq!(counted.0, 200, "{counted:?}");
}

// docs/specs/security-parity AC-5.6
#[test]
fn permissions_union_and_a_mixed_list_hides_what_it_excludes() {
    let dir = TempDir::new("boot-fls-inc-union");
    let n = node_with(&dir, &role(&[r#"["owner"]"#, r#"["n"]"#]));
    let r = search(&n, r#"{"sort":[{"n":"asc"}]}"#);
    assert_eq!(r.0, 200, "{r:?}");
    assert!(
        r.1.contains(r#""owner":"u""#) && r.1.contains(r#""n":"#),
        "{r:?}"
    );
    assert!(!r.1.contains("secret"), "{r:?}");
    let dir = TempDir::new("boot-fls-inc-mixed");
    let n = node_with(&dir, &role(&[r#"["owner","n","~n"]"#]));
    let r = search(&n, "{}");
    assert_eq!(r.0, 200, "{r:?}");
    assert!(
        r.1.contains("owner") && !r.1.contains(r#""n":"#) && !r.1.contains("secret"),
        "{r:?}"
    );
    let named = search(&n, r#"{"sort":[{"n":"asc"}]}"#);
    assert_eq!(named.0, 403, "{named:?}");
}

// docs/specs/security-parity AC-5.6
#[test]
fn a_pattern_hides_every_match_and_roles_that_hide_differently_show_the_overlap() {
    let dir = TempDir::new("boot-fls-pattern");
    let n = node_with(&dir, &role(&[r#"["~sec*"]"#]));
    let r = search(&n, "{}");
    assert_eq!(r.0, 200, "{r:?}");
    assert!(!r.1.contains("secret") && r.1.contains("owner"), "{r:?}");
    let named = search(&n, r#"{"query":{"term":{"secret":"s1"}}}"#);
    assert_eq!(named.0, 403, "{named:?}");
    // One role hides secret, the other owner: each is shown by the other.
    let dir = TempDir::new("boot-fls-overlap");
    let n = node_with(&dir, &role(&[r#"["~secret"]"#, r#"["~owner"]"#]));
    let r = search(&n, "{}");
    assert_eq!(r.0, 200, "{r:?}");
    assert!(r.1.contains("secret") && r.1.contains("owner"), "{r:?}");
}

// docs/specs/security-parity AC-5.7
#[test]
fn routes_that_cannot_carry_an_include_view_refuse_it() {
    let dir = TempDir::new("boot-fls-inc-routes");
    let n = node_with(&dir, &role(&[r#"["owner"]"#]));
    for (method, target, body) in [
        ("GET", "/docs/_doc/1", None),
        ("POST", "/_msearch", Some("{\"index\":\"docs\"}\n{}\n")),
        ("POST", "/docs/_search?scroll=1m", Some("{}")),
    ] {
        let r = send(&n, USER, method, target, body);
        assert_eq!(r.0, 403, "{method} {target}: {r:?}");
    }
}
