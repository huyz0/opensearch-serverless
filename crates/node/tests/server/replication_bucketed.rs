//! docs/specs/replication AC-14 through booted nodes' routes: a leader
//! index that is a member of a shared bucket is followed like any other.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use oss_testkit::TempDir;

use crate::replication_follow::{
    boot, call, follower, json, start_follow, wait_count, wait_status,
};

/// A leader deployment at `root` where buckets are on, with `one`, a
/// one-shard index that joins a shared bucket, 12 documents published.
fn bucketed_leader(root: &std::path::Path) {
    let node = boot(root, &[("OSS_BUCKETS_ENABLED", "true")]);
    let mapping = r#"{"mappings":{"properties":{"n":{"type":"integer"}}}}"#;
    let r = call(&node, "PUT", "/one", Some(mapping));
    assert_eq!(r.status, 200, "{}", r.text());
    let mut bulk = String::new();
    for n in 0..12 {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"one\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let r = call(&node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    let r = call(&node, "POST", "/one/_flush", None);
    assert_eq!(r.status, 200, "{}", r.text());
}

#[test]
fn a_bucket_member_leader_is_copied_into_a_follower_and_handed_over_by_stop() {
    let leader_root = TempDir::new("follow-bucket-leader");
    let follower_root = TempDir::new("follow-bucket-follower");
    bucketed_leader(leader_root.path());
    let node = follower(follower_root.path(), leader_root.path(), &[]);
    let r = start_follow(&node, "copy", "east", "one");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_status(&node, "copy", "SYNCING");
    assert_eq!(node.followed_shards(), 1);
    let r = call(&node, "GET", "/copy/_settings?flat_settings=true", None);
    assert_eq!(
        json(&r)["copy"]["settings"]["index.number_of_shards"],
        "1",
        "{}",
        r.text()
    );
    wait_count(&node, "copy", 12);

    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/copy/_stop",
        Some("{}"),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    // The node's routing cache sees the lifted block within its refresh.
    let started = Instant::now();
    let r = loop {
        let r = call(
            &node,
            "PUT",
            "/copy/_doc/x?refresh=true",
            Some(r#"{"n":99}"#),
        );
        if r.status != 403 || started.elapsed() > Duration::from_secs(30) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(r.status, 201, "{}", r.text());
    wait_count(&node, "copy", 13);
    // A realtime GET after the stop: a GET while it follows opens a writer
    // on the follower, which `_stop` refuses to hand over (409).
    let r = call(&node, "GET", "/copy/_doc/d7", None);
    assert_eq!(r.status, 200, "{}", r.text());
}

#[test]
fn a_stop_refuses_a_follower_a_realtime_get_opened_a_writer_on() {
    let leader_root = TempDir::new("follow-bucket-held-leader");
    let follower_root = TempDir::new("follow-bucket-held-follower");
    bucketed_leader(leader_root.path());
    let node = follower(follower_root.path(), leader_root.path(), &[]);
    let r = start_follow(&node, "copy", "east", "one");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_status(&node, "copy", "SYNCING");
    wait_count(&node, "copy", 12);
    // The GET opens a writer at the landed step's term: a publish of its
    // own at that term would pass the fence and drop the copied files.
    let r = call(&node, "GET", "/copy/_doc/d7", None);
    assert_eq!(r.status, 200, "{}", r.text());

    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/copy/_stop",
        Some("{}"),
    );
    // Once the writer has claimed the landed manifest (it names the
    // writer), the shard is already handed over and the stop is 200; until
    // then the stop refuses the held head. Either way the copied documents
    // stay.
    if r.status == 409 {
        assert!(r.text().contains("held by a writer"), "{}", r.text());
        let r = call(
            &node,
            "PUT",
            "/copy/_doc/x?refresh=true",
            Some(r#"{"n":99}"#),
        );
        assert_eq!(r.status, 403, "{}", r.text());
        wait_count(&node, "copy", 12);
        return;
    }
    assert_eq!(r.status, 200, "{}", r.text());
    let started = Instant::now();
    let r = loop {
        let r = call(
            &node,
            "PUT",
            "/copy/_doc/x?refresh=true",
            Some(r#"{"n":99}"#),
        );
        if r.status != 403 || started.elapsed() > Duration::from_secs(30) {
            break r;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(r.status, 201, "{}", r.text());
    wait_count(&node, "copy", 13);
}
