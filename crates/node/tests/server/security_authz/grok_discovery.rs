use super::*;

#[test]
fn grok_discovery_requires_the_stock_ingest_action() {
    let path = "/_ingest/processor/grok?filter_path=patterns.WORD";
    let granted =
        node_with(r#"{"cluster_permissions":["cluster:admin/ingest/processor/grok/get"]}"#);
    let denied = node_with(r#"{"cluster_permissions":["cluster:admin/script_context/get"]}"#);
    let allowed = send(&granted, USER, "GET", path, None);
    assert_eq!(allowed.0, 200, "{allowed:?}");
    assert_eq!(allowed.1, r#"{"patterns":{"WORD":"\\b\\w+\\b"}}"#);
    let refused = send(&denied, USER, "GET", path, None);
    assert_eq!(refused.0, 403, "{refused:?}");
    assert!(
        refused
            .1
            .contains("cluster:admin/ingest/processor/grok/get"),
        "{refused:?}"
    );
}
