//! docs/specs/replication AC-26 through booted nodes: a follow whose leader
//! leaves the bucket it reads is followed to the leader's new place; a
//! follow whose leader is deleted, or deleted and created again, pauses
//! saying so, and the second refuses a resume. An idle follow reads its
//! leader's descriptor about once `leader_check_millis`. Both deployments
//! share one S3 emulator under different bases, so requests are counted
//! by key.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::emulator::http::S3Server;
use oss_blob::{Credentials, Emulator, S3Op};
use oss_node::boot::Node;
use oss_node::writer::migrate::follow;

use crate::replication_follow::{call, start_follow, status, wait_count, wait_status};
use crate::replication_leader_bucket::{BUCKET, boot, index_docs, wait_count_within};

/// GETs of leader index `index`'s descriptor so far.
fn descriptor_reads(store: &Emulator, index: &str) -> u64 {
    store.requests_under(S3Op::Get, &format!("lead/indices/{index}"))
}

/// Makes leader index `index` with a few documents.
fn make(leader: &Node, index: &str) {
    let r = call(
        leader,
        "PUT",
        &format!("/{index}"),
        Some(r#"{"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    index_docs(leader, index, 0, 4);
}

/// Waits until `follower` is paused by the stream itself (a reason that
/// starts `AutoPaused: `), for up to a minute: a pause by hand never counts.
fn wait_paused(node: &Node, follower: &str) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let now = status(node, follower);
        let auto = now["reason"]
            .as_str()
            .is_some_and(|r| r.starts_with("AutoPaused: "));
        if now["status"] == "PAUSED" && auto {
            return now;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "still {now}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_follow_learns_its_leader_moved_was_deleted_or_was_replaced() {
    let store = Arc::new(Emulator::new(1 << 28, 13));
    let server = S3Server::start(
        Arc::clone(&store),
        BUCKET,
        "us-east-1",
        Credentials::new("replaccess", "replsecret"),
    )
    .expect("the S3 front end");
    let leader = boot(&server, "lead/", false);
    let r = call(
        &leader,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wal.node_log.commits.checkpoint_millis":1000}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    make(&leader, "logs");
    make(&leader, "metrics");

    let node = boot(&server, "foll/", false);
    let body = format!(
        "{{\"persistent\":{{\"cluster.remote.east.store.type\":\"s3\",\
         \"cluster.remote.east.store.bucket\":\"{BUCKET}\",\
         \"cluster.remote.east.store.prefix\":\"lead/\",\
         \"serverless.replication.poll_millis\":200,\
         \"serverless.replication.idle_max_millis\":400,\
         \"serverless.replication.registry_read_millis\":10000,\
         \"serverless.replication.leader_check_millis\":2000}}}}"
    );
    let r = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    // The node learns its live members from its dead-log pass, about 20 s
    // after boot here: a follow started before then waits for its server.
    std::thread::sleep(Duration::from_secs(30));
    for (follower, index) in [("copy", "logs"), ("mcopy", "metrics")] {
        let r = start_follow(&node, follower, "east", index);
        assert_eq!(r.status, 200, "{}", r.text());
        wait_status(&node, follower, "SYNCING");
        wait_count(&node, follower, 4);
        // A write reaches it: the node's worker holds it.
        index_docs(&leader, index, 4, 6);
        wait_count_within(&node, follower, 6, Duration::from_secs(120));
    }

    // Quiet: each follow reads its leader's descriptor about once
    // leader_check_millis, and nothing more of it.
    let before = descriptor_reads(&store, "metrics");
    std::thread::sleep(Duration::from_secs(10));
    let reads = descriptor_reads(&store, "metrics") - before;
    oss_testkit::budget::check(
        "replication.leader_check.gets",
        reads,
        "an idle follow over 10 s with a 2 s leader check",
    );
    assert!(reads >= 2, "the leader is checked: {reads} reads");

    // Moved: the record names a bucket the leader is not in, as when the
    // leader moved out of one. The follow finds no commit there, reads the
    // leader's descriptor, and follows it to its own shards again.
    let (record, at) = follow::read(&*store, "foll/", "copy")
        .expect("reads")
        .expect("a record");
    let mut elsewhere = record.clone();
    elsewhere.leader_bucket = Some("nowhere".to_owned());
    elsewhere.epoch = record.epoch + 1;
    follow::swap(&*store, "foll/", at, &elsewhere)
        .expect("swaps")
        .expect("unmoved");
    index_docs(&leader, "logs", 6, 8);
    wait_count_within(&node, "copy", 8, Duration::from_secs(60));
    let (moved, _) = follow::read(&*store, "foll/", "copy")
        .expect("reads")
        .expect("a record");
    assert_eq!(moved.leader_bucket, None);
    assert_eq!(moved.epoch, record.epoch + 2);
    assert_eq!(status(&node, "copy")["status"], "SYNCING");

    // Deleted: the follow pauses saying so, and keeps its documents.
    let r = call(&leader, "DELETE", "/logs", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let paused = wait_paused(&node, "copy");
    let reason = paused["reason"].as_str().unwrap_or_default();
    assert!(
        reason.starts_with("AutoPaused: the leader index [logs] was deleted"),
        "{paused}"
    );
    let (record, _) = follow::read(&*store, "foll/", "copy")
        .expect("reads")
        .expect("a record");
    assert_eq!(record.reason_kind, Some(follow::Why::LeaderDeleted));
    wait_count(&node, "copy", 8);

    // Replaced: deleted and made again under its name, the follow pauses,
    // and a resume is refused: its files are another index's. Paused by
    // hand meanwhile, so no step sees the leader between the two.
    let r = call(&node, "POST", "/_plugins/_replication/mcopy/_pause", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let r = call(&leader, "DELETE", "/metrics", None);
    assert_eq!(r.status, 200, "{}", r.text());
    make(&leader, "metrics");
    let r = call(&node, "POST", "/_plugins/_replication/mcopy/_resume", None);
    assert_eq!(r.status, 200, "{}", r.text());
    // No wait for SYNCING here: the first step after the resume may
    // already have paused it again.
    let paused = wait_paused(&node, "mcopy");
    let reason = paused["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("created again"), "{paused}");
    let r = call(&node, "POST", "/_plugins/_replication/mcopy/_resume", None);
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("was replaced"), "{}", r.text());
    // A stop lifts the block, as for any paused follow.
    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/mcopy/_stop",
        Some("{}"),
    );
    assert_eq!(r.status, 200, "{}", r.text());
}
