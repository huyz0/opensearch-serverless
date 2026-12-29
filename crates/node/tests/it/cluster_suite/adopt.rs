//! docs/specs/index-migration AC-13: the node running a migration stops
//! reaching the store while the run waits to fence, as a crashed or cut-off
//! node does; with no write and no resume asked, a live node takes the run
//! over and cuts over, and the stopped node's run, once it reaches the
//! store again, writes nothing more.

use std::time::Duration;

use super::{SHARDS, TTL_MS, ended};
use crate::suite_rig::{Cluster, wait_for};

/// [`super::migration_cluster`], each node behind a freezer and learning
/// its live members every 200 ms.
fn frozen_cluster() -> Cluster {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.set("OSS_JANITOR_EVERY_MS", "200");
    for id in ["n1", "n2", "n3"] {
        cluster.add_behind(id);
    }
    wait_for("every node sees three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    let mapping = |shards: u32| {
        format!(
            "{{\"settings\":{{\"index\":{{\"number_of_shards\":{shards}}}}},\
             \"mappings\":{{\"properties\":{{\"tenant\":{{\"type\":\"keyword\"}}}}}}}}"
        )
    };
    for (index, shards) in [("src", 1), ("dst", SHARDS)] {
        let made = cluster.call(0, "PUT", &format!("/{index}"), Some(&mapping(shards)));
        assert_eq!(made.status, 200, "{}", made.text());
    }
    let mut body = String::new();
    for id in 0..40 {
        let tenant = if id % 2 == 0 { "a" } else { "b" };
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"src\",\"_id\":\"{id}\"}}}}\n{{\"tenant\":\"{tenant}\"}}\n"
        ));
    }
    wait_for("the source's bulk never succeeded", 60, || {
        let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
        r.status == 200 && r.text().contains("\"errors\":false")
    });
    cluster
}

#[test]
fn a_migration_whose_node_stopped_is_taken_over_on_its_own() {
    let cluster = frozen_cluster();
    let start =
        r#"{"source":"src","target":"dst","query":{"term":{"tenant":"a"}},"wait_for_signal":"go"}"#;
    let slot = super::start_on_holder(&cluster, "adopted", start);
    wait_for("the run never caught up", 60, || {
        cluster
            .call(slot, "GET", "/_serverless/migrations/adopted", None)
            .text()
            .contains("\"phase\":\"catching_up\"")
    });
    cluster.freeze(slot);
    let other = (0..3).find(|s| *s != slot).expect("another node");
    let stopped = format!("\"node\":\"n{}\"", slot + 1);
    wait_for("the run was never taken over", 90, || {
        let text = cluster
            .call(other, "GET", "/_serverless/migrations/adopted", None)
            .text();
        assert!(!text.contains("\"phase\":\"failed\""), "{text}");
        text.contains("\"phase\":\"catching_up\"") && !text.contains(&stopped)
    });
    let r = cluster.call(
        other,
        "POST",
        "/_serverless/migrations/adopted/_signal/go",
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let record = ended(&cluster, other, "adopted");
    assert!(record.contains("\"phase\":\"cut_over\""), "{record}");
    // The stopped node reaches the store again: its run's record is not its
    // own any more, so it writes nothing over the cutover.
    cluster.thaw(slot);
    std::thread::sleep(Duration::from_millis(TTL_MS));
    let after = cluster
        .call(other, "GET", "/_serverless/migrations/adopted", None)
        .text();
    assert_eq!(after, record, "nothing written after the cutover");
    // The target holds the subset, each document read from its writer.
    for id in 0..40 {
        let r = cluster.call(other, "GET", &format!("/dst/_doc/{id}"), None);
        let want = if id % 2 == 0 { 200 } else { 404 };
        assert_eq!(r.status, want, "{id}: {}", r.text());
    }
}
