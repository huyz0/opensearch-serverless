use super::*;

#[test]
fn alias_write_identifiers_preserve_the_all_access_rule() {
    let role = r#"{"cluster_permissions":[],"index_permissions":[{
        "index_patterns":["payroll"],"allowed_actions":["indices:admin/aliases"]}]}"#;
    let r = node_with(role);
    for (method, path, body) in [
        (
            "PUT",
            "/_alias",
            r#"{"index":"payroll","alias":"root-alias"}"#,
        ),
        ("POST", "/_aliases/named-alias", r#"{"index":"payroll"}"#),
        ("PUT", "/payroll/_aliases", r#"{"alias":"short-alias"}"#),
    ] {
        let denied = send(&r, USER, method, path, Some(body));
        assert_eq!(denied.0, 403, "{method} {path}: {denied:?}");
        let allowed = send(&r, ADMIN, method, path, Some(body));
        assert_eq!(allowed.0, 200, "{method} {path}: {allowed:?}");
    }
}

#[test]
fn an_index_created_with_an_alias_is_not_made_for_a_user_who_may_only_create() {
    let r = node_with(
        r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["indices:admin/create"]}]}"#,
    );
    let reply = send(
        &r,
        USER,
        "PUT",
        "/docsnew",
        Some(r#"{"aliases":{"payroll_alias":{}}}"#),
    );
    assert!(reply.0 != 200 && reply.0 != 201, "{reply:?}");
}
