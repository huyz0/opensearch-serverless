//! docs/specs/ebs-opt-in AC-6: a booted writer started with the cluster's
//! publish gate off gates an index that sets its own mode, with no restart,
//! and publishes every other index as before.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use oss_node::boot::start;
use oss_testkit::TempDir;

/// `pairs` in the cluster register under `root`, as a `PUT` sets them.
fn seed(root: &std::path::Path, pairs: &[(&str, Option<&str>)]) {
    let store: std::sync::Arc<dyn oss_blob::BlobStore> =
        std::sync::Arc::new(oss_blob::FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    // The host's own disk may be past stock's marks; placement by disk
    // class has tests of its own.
    let mut all = pairs.to_vec();
    all.push((
        "cluster.routing.allocation.disk.threshold_enabled",
        Some("false"),
    ));
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(&all, &mut buf)
        .unwrap();
}

// docs/specs/ebs-opt-in AC-6
#[test]
fn an_index_gates_itself_on_a_writer_started_with_the_cluster_gate_off() {
    let dir = TempDir::new("ebs-opt-in");
    // The cluster's gate stays off (its default); two copies in one zone.
    seed(
        dir.path(),
        &[
            ("serverless.copies.min_zones", Some("1")),
            ("serverless.copies.confirm_timeout_millis", Some("500")),
        ],
    );
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_REFRESH_VISIBILITY" => Some("owner".to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("100".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    let node = start(&config).expect("starts");
    let addr = node.addr();
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    let published = |index: &str, id: u32| {
        let put = support::request(
            addr,
            "PUT",
            &format!("/{index}/_doc/{id}"),
            Some(br#"{"n":1}"#),
        );
        (200..300).contains(&put.status)
            && support::request(addr, "POST", &format!("/{index}/_refresh"), None).text() == ok
    };
    let until = |index: &str, id: u32| {
        let end = std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(20))
            .expect("near");
        while !published(index, id) {
            assert!(std::time::Instant::now() < end, "{index} never published");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    // An index with no mode of its own follows the cluster's off.
    assert_eq!(support::request(addr, "PUT", "/plain", None).status, 200);
    assert!(published("plain", 1), "off publishes as before");
    let stats =
        || support::request(addr, "GET", "/_nodes/_local/stats/serverless_copies", None).text();
    assert!(
        !stats().contains("\"mode\""),
        "no gating: no section, {}",
        stats()
    );
    // An index enforcing on its own, with no holder: not taken.
    let gated = br#"{"settings":{"index.serverless.copies.publish_gate":"enforce"}}"#;
    assert_eq!(
        support::request(addr, "PUT", "/gated", Some(gated)).status,
        200
    );
    let put = support::request(addr, "PUT", "/gated/_doc/1", Some(br#"{"n":1}"#));
    assert!(put.text().contains("too few holders"), "{}", put.text());
    let shown = stats();
    assert!(
        shown.contains("\"mode\"") && shown.contains("\"infeasible\""),
        "a shard refused at open shows the gates: {shown}"
    );
    assert!(published("plain", 2), "the other index still publishes");
    // Set off: the next write publishes, still with no restart.
    let off = br#"{"index.serverless.copies.publish_gate":"off"}"#;
    let reply = support::request(addr, "PUT", "/gated/_settings", Some(off));
    assert_eq!(reply.status, 200, "{}", reply.text());
    until("gated", 2);
    // The plain index turned to enforce: an open shard keeps taking writes
    // but its refresh no longer publishes.
    let on = br#"{"index.serverless.copies.publish_gate":"enforce"}"#;
    let reply = support::request(addr, "PUT", "/plain/_settings", Some(on));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let end = std::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(20))
        .expect("near");
    while published("plain", 3) {
        assert!(std::time::Instant::now() < end, "plain never gated");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}
