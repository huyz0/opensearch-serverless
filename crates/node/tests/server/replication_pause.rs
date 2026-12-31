//! docs/specs/replication AC-24 through booted nodes: a paused follow keeps
//! its follower's write block, lands nothing and makes no request of the
//! leader or of its record, a registry backstop read included; a resume
//! takes it on from where it was. Both deployments share one S3 emulator
//! under different bases, so requests are counted by key.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;
use std::time::Duration;

use oss_blob::emulator::http::S3Server;
use oss_blob::{Credentials, Emulator, S3Op};
use oss_node::boot::Node;

use oss_node::writer::migrate::bucket::{self, State as EntryState};
use oss_node::writer::migrate::follow;

use crate::replication_follow::{call, json, start_follow, status, wait_count, wait_status};
use crate::replication_leader_bucket::{BUCKET, boot, index_docs, wait_count_within};

fn post(node: &Node, follower: &str, action: &str, body: Option<&str>) -> crate::support::Reply {
    call(
        node,
        "POST",
        &format!("/_plugins/_replication/{follower}/{action}"),
        body,
    )
}

/// Requests of the follower's node that a paused follow must not make:
/// the leader's registers and files, and the follow's record.
fn follow_requests(store: &Emulator) -> u64 {
    [
        (S3Op::Get, "lead/segments/"),
        (S3Op::Head, "lead/segments/"),
        (S3Op::Get, "foll/replications/"),
    ]
    .into_iter()
    .map(|(op, prefix)| store.requests_under(op, prefix))
    .sum()
}

/// The state of the follow `copy`'s registry entry.
fn entry(store: &Emulator) -> Option<EntryState> {
    crate::replication_leader_bucket::paused_entry(store, "copy")
}

/// Marks the follow `copy`'s registry entry paused or active, as a mark
/// that did or did not reach.
fn set_entry(store: &Emulator, paused: bool) {
    let root = bucket::replications("foll/");
    let count = bucket::count(store, &root).expect("count");
    let (record, _) = follow::read(store, "foll/", "copy")
        .expect("reads")
        .expect("a record");
    bucket::mark_paused(store, &root, count, ("copy", record.started_millis), paused)
        .expect("marks");
}

/// Waits until the follow `copy`'s registry entry is `want`.
fn wait_entry(store: &Emulator, want: EntryState, within: Duration) {
    let started = std::time::Instant::now();
    while entry(store) != Some(want) {
        assert!(started.elapsed() < within, "entry still {:?}", entry(store));
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_paused_follow_costs_nothing_and_a_resume_takes_it_on() {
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
    let r = call(
        &leader,
        "PUT",
        "/logs",
        Some(r#"{"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    index_docs(&leader, "logs", 0, 4);

    let node = boot(&server, "foll/", false);
    let body = format!(
        "{{\"persistent\":{{\"cluster.remote.east.store.type\":\"s3\",\
         \"cluster.remote.east.store.bucket\":\"{BUCKET}\",\
         \"cluster.remote.east.store.prefix\":\"lead/\",\
         \"serverless.replication.poll_millis\":200,\
         \"serverless.replication.idle_max_millis\":400,\
         \"serverless.replication.registry_read_millis\":10000}}}}"
    );
    let r = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    // The node learns its live members from its dead-log pass, about 20 s
    // after boot here: a follow started before then waits for its server.
    std::thread::sleep(Duration::from_secs(30));
    let r = start_follow(&node, "copy", "east", "logs");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_status(&node, "copy", "SYNCING");
    wait_count(&node, "copy", 4);
    // A write reaches it: the node's worker holds it (a node that does not
    // know its live members yet serves no registry bucket until its
    // backstop read).
    index_docs(&leader, "logs", 4, 6);
    wait_count_within(&node, "copy", 6, Duration::from_secs(120));

    // Paused: the reason asked, a second pause refused as stock refuses it.
    let r = post(&node, "copy", "_pause", Some(r#"{"reason":"maintenance"}"#));
    assert_eq!(r.status, 200, "{}", r.text());
    let paused = status(&node, "copy");
    assert_eq!(paused["status"], "PAUSED", "{paused}");
    assert_eq!(paused["reason"], "maintenance", "{paused}");
    let r = post(&node, "copy", "_pause", None);
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("already paused"), "{}", r.text());

    // Writes to the leader do not reach it, the follower stays blocked, and
    // nothing of the leader or the record is read: over a registry backstop
    // read too.
    index_docs(&leader, "logs", 6, 9);
    std::thread::sleep(Duration::from_secs(2));
    let before = follow_requests(&store);
    std::thread::sleep(Duration::from_secs(12));
    let r = call(&node, "GET", "/_plugins/_replication/copy/_status", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let made = follow_requests(&store).saturating_sub(before);
    // The status read above is the record's one GET.
    oss_testkit::budget::check(
        "replication.pause.idle.gets",
        made,
        "a paused follow over 12 s with a 10 s registry backstop, and one _status",
    );
    let r = call(&node, "GET", "/copy/_count", None);
    assert_eq!(json(&r)["count"], 6, "{}", r.text());
    let r = call(
        &node,
        "POST",
        "/_bulk",
        Some("{\"index\":{\"_index\":\"copy\",\"_id\":\"x\"}}\n{\"n\":1}\n"),
    );
    assert!(r.text().contains("cluster_block_exception"), "{}", r.text());

    // Resumed: it catches up, and a second resume is refused.
    let r = post(&node, "copy", "_resume", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let resumed = status(&node, "copy");
    assert_eq!(resumed["status"], "SYNCING", "{resumed}");
    assert!(resumed.get("reason").is_none(), "{resumed}");
    wait_count(&node, "copy", 9);
    let r = post(&node, "copy", "_resume", None);
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("already running"), "{}", r.text());

    // A pause whose entry mark was lost: the server's backstop read finds
    // the entry active over a paused record and marks it paused.
    let r = post(&node, "copy", "_pause", None);
    assert_eq!(r.status, 200, "{}", r.text());
    set_entry(&store, false);
    wait_entry(&store, EntryState::Paused, Duration::from_secs(30));
    // Asked again, a pause marks the entry before it is refused.
    set_entry(&store, false);
    let r = post(&node, "copy", "_pause", None);
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(entry(&store), Some(EntryState::Paused));

    // A resume whose last mark was lost (record syncing, entry paused):
    // asked again, it marks the entry and nudges the server before it is
    // refused, and the follow catches up.
    let (record, at) = follow::read(&*store, "foll/", "copy")
        .expect("reads")
        .expect("a record");
    let mut syncing = record.moved(follow::State::Syncing, None);
    syncing.epoch = record.epoch + 1;
    follow::swap(&*store, "foll/", at, &syncing)
        .expect("swaps")
        .expect("unmoved");
    index_docs(&leader, "logs", 9, 11);
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!(json(&call(&node, "GET", "/copy/_count", None))["count"], 9);
    let r = post(&node, "copy", "_resume", None);
    assert_eq!(r.status, 400, "{}", r.text());
    assert_eq!(entry(&store), Some(EntryState::Active));
    wait_count(&node, "copy", 11);

    // A paused follow stops.
    let r = post(&node, "copy", "_pause", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(status(&node, "copy")["reason"], "User initiated");
    let r = post(&node, "copy", "_stop", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(
        status(&node, "copy")["status"],
        "REPLICATION NOT IN PROGRESS"
    );
    let r = post(&node, "copy", "_resume", None);
    assert_eq!(r.status, 400, "{}", r.text());
}
