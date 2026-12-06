use super::*;

#[test]
fn script_discovery_has_distinct_stock_permissions() {
    for (action, allowed, denied) in [
        (
            "cluster:admin/script_language/get",
            "/_script_language",
            "/_script_context",
        ),
        (
            "cluster:admin/script_context/get",
            "/_script_context",
            "/_script_language",
        ),
    ] {
        let role = format!(r#"{{"cluster_permissions":["{action}"],"index_permissions":[]}}"#,);
        let r = node_with(&role);
        let answer = send(&r, USER, "GET", allowed, None);
        assert_eq!(answer.0, 200, "{allowed}: {answer:?}");
        let answer = send(&r, USER, "GET", denied, None);
        assert_eq!(answer.0, 403, "{denied}: {answer:?}");
    }
}
