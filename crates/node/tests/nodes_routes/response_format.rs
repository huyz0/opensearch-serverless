use super::*;

#[test]
fn cluster_health_uses_shared_formats_and_cat_health_controls_its_table() {
    let r = two_nodes();
    let (refused, requests) = sent(&r, || get(&r, "/_cluster/health/docs?format=yaml"));
    assert_eq!(refused.status, 501, "{}", refused.text());
    assert!(requests.is_empty(), "{requests:?}");
    let refusal: serde_json::Value = serde_json::from_str(&refused.text()).expect("JSON");
    assert_eq!(refusal["error"]["type"], "unsupported_response_format");

    let health = json(&r, "/_cluster/health?format=json");
    assert_eq!(health["cluster_name"], "test-cluster");
    let cat = json(&r, "/_cat/health?format=json");
    assert_eq!(cat[0]["cluster"], "test-cluster");
}

#[test]
fn error_trace_is_taken_on_any_route_and_changes_nothing() {
    let r = rig();
    for target in ["/", "/_cluster/settings", "/_cluster/health"] {
        let plain = get(&r, target);
        let traced = get(&r, &format!("{target}?error_trace=true"));
        assert_eq!(traced.status, plain.status, "{target}: {}", traced.text());
        assert_eq!(traced.text(), plain.text(), "{target}");
    }
}
