//! Dangling inventory and cached fleet-count fixtures.

use super::*;

#[test]
fn dangling_inventory_reports_the_live_node_count_without_store_access() {
    let r = two_nodes();
    r.fake.nodes.store(2, Ordering::SeqCst);
    assert_eq!(
        json(&r, "/_dangling"),
        serde_json::json!({
            "_nodes": {"total":2,"successful":2,"failed":0},
            "cluster_name":"test-cluster",
            "dangling_indices":[]
        })
    );
    let (unknown, requests) = sent(&r, || get(&r, "/_dangling?timeout=1s"));
    assert_eq!(unknown.status, 400, "{}", unknown.text());
    assert!(unknown.text().contains("unrecognized parameter: [timeout]"));
    assert!(requests.is_empty(), "{requests:?}");

    r.fake.unreadable.store(true, Ordering::SeqCst);
    assert_eq!(get(&r, "/_dangling").status, 503);
}

#[test]
fn dangling_inventory_maps_to_the_stock_cluster_action() {
    use oss_node::security_authz::{Rule, rule};
    use oss_rest::Method;

    assert_eq!(
        rule(Some(Method::Get), "/_dangling"),
        Some(Rule::Cluster("cluster:admin/indices/dangling/list")),
    );
}
