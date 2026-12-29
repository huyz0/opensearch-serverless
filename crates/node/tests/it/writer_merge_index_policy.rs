//! docs/specs/ebs-merge-copies AC-2: an index's own `index.merge.policy.*`
//! take the node's place for its shards, checked as stock checks them, and
//! an update reaches a shard already open at its next merge.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use suite_rig::{Cluster, wait_for};

const TTL_MS: u64 = 3_000;

/// The committed segments of shard 0 of `logs`, as `_segments` reads them
/// from its published commit.
fn segments(cluster: &Cluster) -> u64 {
    let r = cluster.call(0, "GET", "/logs/_segments", None);
    assert_eq!(r.status, 200, "{}", r.text());
    r.text()
        .split_once("\"num_committed_segments\":")
        .and_then(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

/// Writes `count` documents from `from`, each published by a refresh.
fn write(cluster: &Cluster, from: usize, count: usize) {
    for i in from..from.saturating_add(count) {
        let body = format!("{{\"index\":{{\"_index\":\"logs\",\"_id\":\"d{i}\"}}}}\n{{\"n\":1}}\n");
        let w = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
        assert_eq!(w.status, 200, "{}", w.text());
        assert!(!w.text().contains("\"errors\":true"), "{}", w.text());
    }
}

#[test]
fn an_indexs_merge_policy_takes_the_nodes_place_and_an_update_reaches_the_open_shard() {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.set("OSS_TAIL_OVERLAY", "false");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let refused = cluster.call(
        0,
        "PUT",
        "/bad",
        Some(r#"{"settings":{"index":{"merge":{"policy":{"segments_per_tier":"1.5"}}}}}"#),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("must be >= 2.0"),
        "{}",
        refused.text()
    );
    let made = cluster.call(
        0,
        "PUT",
        "/logs",
        Some(
            r#"{"settings":{"index":{"number_of_shards":1,"merge":{"policy":{"segments_per_tier":"2","max_merge_at_once":"2","floor_segment":"2mb"}}}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#,
        ),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    // The node's own tier is 8: eight refreshes would leave eight segments.
    write(&cluster, 0, 8);
    let merged = segments(&cluster);
    assert!(
        merged <= 3,
        "the index's tier of 2 merged: {merged} segments"
    );

    let updated = cluster.call(
        0,
        "PUT",
        "/logs/_settings",
        Some(r#"{"index":{"merge":{"policy":{"segments_per_tier":"32","max_merged_segment":"5gb"}}}}"#),
    );
    assert_eq!(updated.status, 200, "{}", updated.text());
    let refused = cluster.call(
        0,
        "PUT",
        "/logs/_settings",
        Some(r#"{"index":{"merge":{"policy":{"max_merge_at_once":"1"}}}}"#),
    );
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("must be >= 2"),
        "{}",
        refused.text()
    );
    let read = cluster.call(0, "GET", "/logs/_settings", None);
    assert_eq!(read.status, 200, "{}", read.text());
    for given in [
        r#""segments_per_tier":"32""#,
        r#""max_merged_segment":"5gb""#,
        r#""max_merge_at_once":"2""#,
        r#""floor_segment":"2mb""#,
    ] {
        assert!(read.text().contains(given), "{given}: {}", read.text());
    }
    // Once the writer's index cache confirms the update (it re-reads a
    // changed index after its confirm interval), a tier of 32 merges
    // nothing: refreshes pile up segments a tier of 2 would merge.
    let mut written = 8;
    wait_for("the open shard follows the update", 60, || {
        write(&cluster, written, 1);
        written = written.saturating_add(1);
        segments(&cluster) >= 12
    });
}
