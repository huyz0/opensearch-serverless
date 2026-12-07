use super::*;

#[test]
fn cat_help_requires_all_access_under_security() {
    let r = node_with(r#"{"cluster_permissions":[],"index_permissions":[]}"#);
    let denied = send(&r, USER, "GET", "/_cat", None);
    assert_eq!(denied.0, 403, "{denied:?}");
    let allowed = send(&r, ADMIN, "GET", "/_cat", None);
    assert_eq!(allowed.0, 200, "{allowed:?}");
    assert!(allowed.1.starts_with("=^.^=\n"));
    let unauthenticated = support::request(r.addr(), "GET", "/_cat", None);
    assert_eq!(unauthenticated.status, 401);
}
