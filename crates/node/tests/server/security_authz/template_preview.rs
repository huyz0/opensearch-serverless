use super::*;

#[test]
fn stored_template_preview_uses_the_template_all_access_rule() {
    let r = node_with(r#"{"cluster_permissions":["cluster:monitor/main"],"index_permissions":[]}"#);
    for (path, status) in [
        ("/_index_template/_simulate", 400),
        ("/_index_template/_simulate/missing", 400),
        ("/_index_template/_simulate_index/unmatched", 200),
    ] {
        let denied = send(&r, USER, "POST", path, None);
        assert_eq!(denied.0, 403, "{path}: {denied:?}");
        let allowed = send(&r, ADMIN, "POST", path, None);
        assert_eq!(allowed.0, status, "{path}: {allowed:?}");
    }
}
