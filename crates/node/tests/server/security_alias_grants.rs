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
