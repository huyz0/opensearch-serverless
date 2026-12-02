//! docs/specs/node-cluster-visibility AC-8: a booted node's searches read
//! their dynamic settings from the cluster register it follows.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_node::boot::start;
use oss_testkit::TempDir;

use crate::boot::{call, config_tail, wait_for};

// docs/specs/node-cluster-visibility AC-8
#[test]
fn a_booted_nodes_searches_follow_the_cluster_registers_pruning_switch() {
    let dir = TempDir::new("boot-follow-prune");
    let node = start(&config_tail(
        dir.path(),
        "n1",
        "30000",
        None,
        Some(("true", "owner")),
    ))
    .expect("starts");
    assert_eq!(node.search_prunes(), Some(false));
    let put = |value: &str| {
        let body = format!(r#"{{"persistent":{{"serverless.search.prune.enabled":{value}}}}}"#);
        let r = call(&node, "PUT", "/_cluster/settings", Some(&body));
        assert_eq!(r.status, 200, "{}", r.text());
    };
    put("true");
    wait_for("the cluster's switch is in force", || {
        node.search_prunes() == Some(true)
    });
    put("null");
    wait_for("removing it returns to the default", || {
        node.search_prunes() == Some(false)
    });
}
