//! docs/specs/security-parity slice 4: a grant on an alias name serves a
//! search through the alias, with the grant's own document-level security,
//! and never reaches the index under another name.

use crate::boot_security_dls::{USER, admin, node_with, send, total};
use oss_testkit::TempDir;

const ALIAS_ONLY: &str = r#"{"index_permissions":[{"index_patterns":["mine"],"allowed_actions":["read"],
    "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"}]}"#;

#[test]
fn a_grant_on_an_alias_serves_a_search_through_it_with_its_own_filter() {
    let dir = TempDir::new("alias-grants");
    let n = node_with(&dir, ALIAS_ONLY);
    let made = admin(
        &n,
        "POST",
        "/_aliases",
        Some(r#"{"actions":[{"add":{"index":"docs","alias":"mine"}}]}"#),
    );
    assert_eq!(made.0, 200, "{made:?}");
    let body = Some(r#"{"track_total_hits":true}"#);
    let through = send(&n, USER, "POST", "/mine/_search", body);
    assert_eq!(through.0, 200, "{through:?}");
    assert_eq!(total(&through.1), 2, "{through:?}");
    assert!(!through.1.contains(r#""owner":"v""#), "{through:?}");
    // The grant is on the alias, not on the index under it.
    let direct = send(&n, USER, "POST", "/docs/_search", body);
    assert_eq!(direct.0, 403, "{direct:?}");
}

const ON_INDEX: &str = r#"{"index_permissions":[{"index_patterns":["docs"],"allowed_actions":["read"],
    "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"}]}"#;

// docs/specs/security-parity AC-81
#[test]
fn a_grant_on_an_index_serves_a_search_and_count_through_its_alias_and_nothing_else() {
    let dir = TempDir::new("alias-on-index");
    let n = node_with(&dir, ON_INDEX);
    assert_eq!(admin(&n, "PUT", "/hidden", Some("{}")).0, 200);
    let actions = r#"{"actions":[
        {"add":{"index":"docs","alias":"mine"}},
        {"add":{"index":"hidden","alias":"theirs"}},
        {"add":{"index":"docs","alias":"both"}},
        {"add":{"index":"hidden","alias":"both"}}]}"#;
    assert_eq!(admin(&n, "POST", "/_aliases", Some(actions)).0, 200);
    let body = Some(r#"{"track_total_hits":true}"#);
    let through = send(&n, USER, "POST", "/mine/_search", body);
    assert_eq!(through.0, 200, "{through:?}");
    assert_eq!(total(&through.1), 2, "{through:?}");
    let count = send(&n, USER, "POST", "/mine/_count", None);
    assert_eq!(count.0, 200, "{count:?}");
    assert!(count.1.contains(r#""count":2"#), "{count:?}");
    // An alias onto an index with no grant, a name that does not exist, an alias of several
    // indices, and a missing name with ignore_unavailable all answer the same 403.
    let refused: Vec<_> = [
        "/theirs/_search",
        "/nothere/_search",
        "/both/_search",
        "/nothere/_search?ignore_unavailable=true",
        "/hidden/_search",
        "/theirs/_count",
        "/nothere/_count",
    ]
    .iter()
    .map(|t| (t, send(&n, USER, "POST", t, body)))
    .collect();
    for (target, reply) in &refused {
        assert_eq!(reply.0, 403, "{target}: {reply:?}");
        assert_eq!(reply.1, refused[0].1.1, "{target} answers differently");
        assert!(
            reply.1.contains("security_exception"),
            "{target}: {reply:?}"
        );
    }
}

const THREE: &str = r#"{"index_permissions":[
    {"index_patterns":["docs","docs2"],"allowed_actions":["read"],
     "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"},
    {"index_patterns":["open"],"allowed_actions":["read"]}]}"#;

// docs/specs/security-parity AC-82
#[test]
fn an_alias_of_several_indices_is_served_only_when_every_member_is_granted_one_query() {
    let dir = TempDir::new("alias-many");
    let n = node_with(&dir, THREE);
    for (name, owner) in [("docs2", "u"), ("open", "u"), ("hidden", "u")] {
        assert_eq!(
            admin(
                &n,
                "PUT",
                &format!("/{name}"),
                Some(r#"{"mappings":{"properties":{"owner":{"type":"keyword"}}}}"#)
            )
            .0,
            200
        );
        let put = admin(
            &n,
            "PUT",
            &format!("/{name}/_doc/1?refresh=true"),
            Some(&format!(r#"{{"owner":"{owner}"}}"#)),
        );
        assert_eq!(put.0, 201, "{put:?}");
    }
    let actions = r#"{"actions":[
        {"add":{"index":"docs","alias":"same"}},{"add":{"index":"docs2","alias":"same"}},
        {"add":{"index":"docs","alias":"differ"}},{"add":{"index":"open","alias":"differ"}},
        {"add":{"index":"docs","alias":"partial"}},{"add":{"index":"hidden","alias":"partial"}}]}"#;
    assert_eq!(admin(&n, "POST", "/_aliases", Some(actions)).0, 200);
    let body = Some(r#"{"track_total_hits":true}"#);
    let same = send(&n, USER, "POST", "/same/_search", body);
    assert_eq!(same.0, 200, "{same:?}");
    // Two of docs' documents belong to u, and docs2's one.
    assert_eq!(total(&same.1), 3, "{same:?}");
    assert!(!same.1.contains(r#""owner":"v""#), "{same:?}");
    let first = send(&n, USER, "POST", "/partial/_search", body);
    for target in ["/differ/_search", "/partial/_search"] {
        let r = send(&n, USER, "POST", target, body);
        assert_eq!(r.0, 403, "{target}: {r:?}");
        assert_eq!(r.1, first.1, "{target} answers differently");
    }
}
