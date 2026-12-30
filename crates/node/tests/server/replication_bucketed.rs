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

/// The owner the head of `shard` of `index` names under `root`, `None`
/// when no head is written or none owns it.
fn head_owner(root: &std::path::Path, index: &str, shard: u32) -> Option<String> {
    use std::sync::Arc;

    use oss_blob::{BlobState, FsStore, StateStore};
    let state = BlobState::new(Arc::new(FsStore::new(root).expect("store")));
    let mut buf = vec![0u8; 1 << 16];
    let read = state
        .read(
            &oss_cluster::heads::shard_head_key("", index, shard),
            &mut buf,
        )
        .expect("reads")?;
    oss_format::ShardHead::parse(&buf[..read.len])
        .expect("parses")
        .owner_node_id
}

#[test]
fn no_writer_opens_on_a_follower_until_its_stop_lifts_the_mark() {
    let leader_root = TempDir::new("follow-bucket-mark-leader");
    let follower_root = TempDir::new("follow-bucket-mark-follower");
    bucketed_leader(leader_root.path());
    let node = follower(follower_root.path(), leader_root.path(), &[]);
    let r = start_follow(&node, "copy", "east", "one");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_status(&node, "copy", "SYNCING");
    wait_count(&node, "copy", 12);
    let r = call(&node, "GET", "/copy/_settings?flat_settings=true", None);
    assert_eq!(
        json(&r)["copy"]["settings"]["index.plugins.replication.follower.leader_index"],
        "east:one",
        "{}",
        r.text()
    );

    // A realtime GET, an update and a refresh: none opens a writer, whose
    // publish at a landed step's term would drop the copied files.
    // A GET reads the published commit (AC-16): found, with its source and
    // sequence number, and a missing id is 404.
    let r = call(&node, "GET", "/copy/_doc/d7", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let doc = json(&r);
    assert_eq!(doc["found"], true, "{}", r.text());
    assert_eq!(doc["_source"]["n"], 7, "{}", r.text());
    assert_eq!(doc["_seq_no"], 7, "{}", r.text());
    assert_eq!(doc["_version"], 1, "{}", r.text());
    assert!(doc["_primary_term"].as_i64() >= Some(1), "{}", r.text());
    let r = call(&node, "GET", "/copy/_doc/none", None);
    assert_eq!(r.status, 404, "{}", r.text());
    let r = call(&node, "GET", "/copy/_source/d3", None);
    assert_eq!(json(&r)["n"], 3, "{}", r.text());
    let r = call(
        &node,
        "POST",
        "/copy/_mget",
        Some(r#"{"ids":["d1","none"]}"#),
    );
    let docs = &json(&r)["docs"];
    assert_eq!(docs[0]["_source"]["n"], 1, "{}", r.text());
    assert_eq!(docs[1]["found"], false, "{}", r.text());
    let r = call(
        &node,
        "POST",
        "/copy/_update/d7",
        Some(r#"{"doc":{"n":70}}"#),
    );
    assert_eq!(r.status, 403, "{}", r.text());
    let r = call(&node, "POST", "/copy/_refresh", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(&node, "GET", "/copy/_doc/d7?refresh=true", None);
    assert_eq!(r.status, 200, "{}", r.text());
    // A reindex from the follower reads its source documents through a
    // writer, which the follow refuses to open (a gap: stock reads them).
    let r = call(&node, "PUT", "/elsewhere", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(
        &node,
        "POST",
        "/_reindex",
        Some(r#"{"source":{"index":"copy"},"dest":{"index":"elsewhere"}}"#),
    );
    assert_eq!(r.status, 503, "{}", r.text());
    assert!(r.text().contains("follows a leader index"), "{}", r.text());
    assert_eq!(head_owner(follower_root.path(), "copy", 0), None);
    // The mark is the follow's: a settings update neither sets nor removes it.
    for body in [
        r#"{"index.plugins.replication.follower.leader_index":null}"#,
        r#"{"index.plugins.replication.follower.leader_index":"other"}"#,
    ] {
        let r = call(&node, "PUT", "/copy/_settings", Some(body));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
    }

    // The block is the stop's to lift while the mark is stored, whatever
    // the record says: a stop cut short has not raised the heads.
    let r = call(
        &node,
        "PUT",
        "/copy/_settings",
        Some(r#"{"index.blocks.write":false}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("_stop lifts"), "{}", r.text());
    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/copy/_stop",
        Some("{}"),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(&node, "GET", "/copy/_settings?flat_settings=true", None);
    let settings = &json(&r)["copy"]["settings"];
    assert!(
        settings
            .get("index.plugins.replication.follower.leader_index")
            .is_none(),
        "{}",
        r.text()
    );
    // The node's routing cache sees the lift within its refresh; a write
    // then opens a writer, which owns the head.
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
    assert!(head_owner(follower_root.path(), "copy", 0).is_some());
    let r = call(&node, "GET", "/copy/_doc/d7", None);
    assert_eq!(r.status, 200, "{}", r.text());
    wait_count(&node, "copy", 13);
}
