//! docs/specs/security-parity slice 7: a document-level security query takes
//! `${attr.internal.<name>}` from the stored user's attributes, and a user
//! without the attribute reads nothing.

use crate::boot_security_dls::{USER, admin, node_with, send, total};
use oss_testkit::TempDir;

const BY_ATTRIBUTE: &str = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
    "dls":"{\"term\":{\"owner\":\"${attr.internal.owner}\"}}"}]}"#;

const API: &str = "/_plugins/_security/api";

#[test]
fn a_query_takes_an_internal_attribute_and_a_user_without_it_is_refused() {
    let dir = TempDir::new("attr-dls");
    let n = node_with(&dir, BY_ATTRIBUTE);
    let body = Some(r#"{"track_total_hits":true}"#);
    let without = send(&n, USER, "POST", "/docs/_search", body);
    assert_eq!(without.0, 403, "{without:?}");
    let with = admin(
        &n,
        "PUT",
        &format!("{API}/internalusers/u"),
        Some(r#"{"password":"Zz9!longEnough","attributes":{"owner":"v"}}"#),
    );
    assert_eq!(with.0, 200, "{with:?}");
    let seen = send(&n, USER, "POST", "/docs/_search", body);
    assert_eq!(seen.0, 200, "{seen:?}");
    assert_eq!(total(&seen.1), 1, "{seen:?}");
    assert!(
        seen.1.contains(r#""owner":"v""#) && !seen.1.contains(r#""owner":"u""#),
        "{seen:?}"
    );
    // A value cannot leave its string.
    let hostile = admin(
        &n,
        "PUT",
        &format!("{API}/internalusers/u"),
        Some(r#"{"password":"Zz9!longEnough","attributes":{"owner":"v\"}},{\"match_all\":{}"}}"#),
    );
    assert_eq!(hostile.0, 200, "{hostile:?}");
    let none = send(&n, USER, "POST", "/docs/_search", body);
    assert_eq!(none.0, 200, "{none:?}");
    assert_eq!(total(&none.1), 0, "{none:?}");
}
