use super::*;

#[test]
fn root_delete_needs_all_access_before_resolving_the_query_index() {
    let role = r#"{"cluster_permissions":[],"index_permissions":[{"index_patterns":["payroll"],"allowed_actions":["indices:admin/delete"]}]}"#;
    let r = node_with(role);
    let denied = send(&r, USER, "DELETE", "/?index=payroll", None);
    assert_eq!(denied.0, 403, "{denied:?}");
    let allowed = send(&r, ADMIN, "DELETE", "/?index=payroll", None);
    assert_eq!(allowed, (200, r#"{"acknowledged":true}"#.to_owned()));

    let named = node_with(role);
    assert_eq!(
        send(&named, USER, "DELETE", "/payroll", None),
        (200, r#"{"acknowledged":true}"#.to_owned()),
    );
}
