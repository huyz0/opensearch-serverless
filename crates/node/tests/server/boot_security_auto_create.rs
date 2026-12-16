//! docs/specs/write-auto-create: with security on, a write makes a missing
//! index only for a role that holds `indices:admin/auto_create` on its name.

use super::boot_security_dls::{USER, admin, node_with, send};
use oss_testkit::TempDir;

const WRITE_ONLY: &str = r#"{"index_permissions":[{"index_patterns":["logs-*","docs*"],"allowed_actions":["indices:data/write/*"]}]}"#;
const WRITE_AND_CREATE: &str = r#"{"index_permissions":[{"index_patterns":["logs-*","docs*"],"allowed_actions":["indices:data/write/*","indices:admin/auto_create"]}]}"#;

// AC-9
#[test]
fn a_role_without_the_auto_create_action_is_refused_and_nothing_is_made() {
    let dir = TempDir::new("boot-sec-auto-denied");
    let n = node_with(&dir, WRITE_ONLY);
    let r = send(&n, USER, "PUT", "/logs-1/_doc/1", Some("{}"));
    assert_eq!(r.0, 403, "{r:?}");
    assert!(r.1.contains("security_exception"), "{r:?}");
    assert!(r.1.contains("indices:admin/auto_create"), "{r:?}");
    let seen = admin(&n, "GET", "/logs-1", None);
    assert_eq!(seen.0, 404, "{seen:?}");
}

// AC-9
#[test]
fn a_role_with_the_action_makes_the_index_on_a_name_it_covers_only() {
    let dir = TempDir::new("boot-sec-auto-granted");
    let n = node_with(&dir, WRITE_AND_CREATE);
    let made = send(&n, USER, "PUT", "/logs-1/_doc/1", Some("{}"));
    assert_eq!(made.0, 201, "{made:?}");
    assert_eq!(admin(&n, "GET", "/logs-1", None).0, 200);
    // A name the role's patterns do not cover is refused before any create.
    let other = send(&n, USER, "PUT", "/other-1/_doc/1", Some("{}"));
    assert_eq!(other.0, 403, "{other:?}");
    assert_eq!(admin(&n, "GET", "/other-1", None).0, 404);
}

// AC-9
#[test]
fn a_system_index_is_not_made_by_a_caller_without_all_access() {
    let dir = TempDir::new("boot-sec-auto-system");
    let role = r#"{"index_permissions":[{"index_patterns":["*"],"allowed_actions":["indices:data/write/*","indices:admin/auto_create"]}]}"#;
    let n = node_with(&dir, role);
    let r = send(&n, USER, "PUT", "/.opendistro_security/_doc/1", Some("{}"));
    assert_eq!(r.0, 403, "{r:?}");
}
