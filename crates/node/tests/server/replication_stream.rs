//! docs/specs/replication AC-17 and AC-18 through booted nodes' routes: a
//! follow past its first copy is kept in step by the node serving its
//! registry bucket, with no request to the follower but `_start`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use oss_testkit::TempDir;

use super::replication_follow::{boot, call, follower, json, start_follow, wait_status};

/// `index`'s document count on `node` once it is `want`, within `within`.
fn wait_count(node: &oss_node::boot::Node, index: &str, want: u64, within: Duration) {
    let started = Instant::now();
    loop {
        let r = call(node, "GET", &format!("/{index}/_count"), None);
        if r.status == 200 && json(&r)["count"] == want {
            return;
        }
        assert!(
            started.elapsed() < within,
            "{index} count is {} {}, waiting for {want}",
            r.status,
            r.text()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn index_docs(node: &oss_node::boot::Node, from: u32, to: u32) {
    let mut bulk = String::new();
    for n in from..to {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"logs\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let r = call(node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    let r = call(node, "POST", "/logs/_flush", None);
    assert_eq!(r.status, 200, "{}", r.text());
}

#[test]
fn a_document_indexed_on_the_leader_after_the_first_copy_reaches_the_follower() {
    let (leader_root, follower_root) = (TempDir::new("stream-l"), TempDir::new("stream-f"));
    let leader = boot(leader_root.path(), &[]);
    // A leader writes its shard registers a checkpoint age after its
    // commits: a second here, so its writes are published within the test.
    let r = call(
        &leader,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wal.node_log.commits.checkpoint_millis":1000}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(
        &leader,
        "PUT",
        "/logs",
        Some(
            r#"{"settings":{"number_of_shards":2},"mappings":{"properties":{"n":{"type":"integer"}}}}"#,
        ),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    index_docs(&leader, 0, 20);
    let node = follower(follower_root.path(), leader_root.path(), &[]);
    let r = call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(
            r#"{"persistent":{"serverless.replication.poll_millis":200,"serverless.replication.idle_max_millis":400}}"#,
        ),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    // The node learns its live members from its dead-log pass, about 20 s
    // after boot here; the cluster's first follow starts after that, before
    // any follow registered the registry, and must still find its server.
    std::thread::sleep(Duration::from_secs(30));
    let r = start_follow(&node, "copy", "east", "logs");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_status(&node, "copy", "SYNCING");
    wait_count(&node, "copy", 20, Duration::from_secs(30));
    // Leader writes after the first copy: the bucket's server copies them.
    index_docs(&leader, 20, 25);
    wait_count(&node, "copy", 25, Duration::from_secs(60));
    index_docs(&leader, 25, 26);
    wait_count(&node, "copy", 26, Duration::from_secs(60));
    assert_eq!(
        super::replication_follow::status(&node, "copy")["status"],
        "SYNCING"
    );
}
