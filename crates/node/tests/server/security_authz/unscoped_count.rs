use super::*;

#[test]
fn unscoped_count_requires_all_access() {
    let role = r#"{"cluster_permissions":[],"index_permissions":[{
        "index_patterns":["payroll"],"allowed_actions":["indices:data/read/search"]}]}"#;
    let node = node_with(role);
    assert_eq!(send(&node, USER, "GET", "/payroll/_count", None).0, 200);
    for path in ["/_count", "/_count?index=payroll", "/_cat/count"] {
        let denied = send(&node, USER, "GET", path, None);
        assert_eq!(denied.0, 403, "{path}: {denied:?}");
        let allowed = send(&node, ADMIN, "GET", path, None);
        assert_eq!(allowed.0, 200, "{path}: {allowed:?}");
    }
}
