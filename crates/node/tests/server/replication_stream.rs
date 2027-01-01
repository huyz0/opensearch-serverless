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

/// A leader `logs` of two shards holding 20 documents that publishes
/// within a second, and a follower node polling every 200 ms that knows its
/// live members, with `settings` set too.
fn pair(
    leader_root: &std::path::Path,
    follower_root: &std::path::Path,
    settings: &str,
) -> (oss_node::boot::Node, oss_node::boot::Node) {
    let leader = boot(leader_root, &[]);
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
    let node = follower(follower_root, leader_root, &[]);
    let body = format!(
        r#"{{"persistent":{{"serverless.replication.poll_millis":200,"serverless.replication.idle_max_millis":400{settings}}}}}"#
    );
    let r = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    // The node learns its live members from its dead-log pass, about 20 s
    // after boot here; the cluster's first follow starts after that, before
    // any follow registered the registry, and must still find its server.
    std::thread::sleep(Duration::from_secs(30));
    (leader, node)
}

#[test]
fn a_document_indexed_on_the_leader_after_the_first_copy_reaches_the_follower() {
    let (leader_root, follower_root) = (TempDir::new("stream-l"), TempDir::new("stream-f"));
    let (leader, node) = pair(leader_root.path(), follower_root.path(), "");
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

/// The active registry entries of `follower_root`'s bucket of `name`.
fn active(follower_root: &std::path::Path, name: &str) -> Vec<String> {
    use oss_node::writer::migrate::bucket;
    let store = oss_blob::FsStore::new(follower_root).expect("opens");
    let count = bucket::count(&store, &bucket::replications("")).expect("count");
    let b = bucket::bucket_of(name, count);
    bucket::scan(&store, &bucket::replications(""), b)
        .expect("scans")
        .into_iter()
        .map(|e| e.id)
        .collect()
}

/// Whether bucket pages of `follower_root` name run `name` in any state:
/// a follow that ended has no entry at all.
fn named(follower_root: &std::path::Path, name: &str) -> bool {
    use oss_node::writer::migrate::bucket;
    let store = oss_blob::FsStore::new(follower_root).expect("opens");
    let root = bucket::replications("");
    let count = bucket::count(&store, &root).expect("count");
    let b = bucket::bucket_of(name, count);
    let mut number: u32 = 0;
    while let Some((page, _)) = bucket::read_page(&store, &root, b, number).expect("reads") {
        if page.entries.iter().any(|e| e.id == name) {
            return true;
        }
        if !page.more {
            return false;
        }
        number = number.saturating_add(1);
    }
    false
}

/// `follower`'s status once `done` holds of it, within 60 s.
fn wait_until(
    node: &oss_node::boot::Node,
    follower: &str,
    done: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let now = super::replication_follow::status(node, follower);
        if done(&now) {
            return now;
        }
        assert!(started.elapsed() < Duration::from_secs(60), "still {now}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_follow_past_the_cap_says_why_a_stop_ends_its_entry_and_an_orphan_entry_goes() {
    use oss_node::writer::migrate::bucket::{self, Entry, Kind, State};
    let (leader_root, follower_root) = (TempDir::new("stream-cap-l"), TempDir::new("stream-cap-f"));
    let (_leader, node) = pair(
        leader_root.path(),
        follower_root.path(),
        r#","serverless.replication.max_followed_shards":2,"serverless.replication.registry_read_millis":10000"#,
    );
    let r = start_follow(&node, "copy", "east", "logs");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_status(&node, "copy", "SYNCING");
    // A second follow of two shards is past this node's two.
    let r = start_follow(&node, "over", "east", "logs");
    assert_eq!(r.status, 200, "{}", r.text());
    let over = wait_until(&node, "over", |s| {
        s["reason"]
            .as_str()
            .is_some_and(|r| r.contains("max_followed_shards"))
    });
    assert_eq!(over["status"], "SYNCING", "{over}");
    // An entry with no record, started long ago, in the bucket of a follow
    // the node serves: the next read of that bucket removes it.
    let store = oss_blob::FsStore::new(follower_root.path()).expect("opens");
    let root = bucket::replications("");
    let count = bucket::count(&store, &root).expect("count");
    let ghost = (0..100_000)
        .map(|n| format!("ghost-{n}"))
        .find(|g| bucket::bucket_of(g, count) == bucket::bucket_of("copy", count))
        .expect("a name in copy's bucket");
    let entry = Entry {
        id: ghost.clone(),
        kind: Kind::Replication,
        source: "east:logs".into(),
        target: ghost.clone(),
        state: State::Active,
        started_millis: 1,
        runner: None,
    };
    bucket::put(&store, &root, count, &entry).expect("puts");
    assert!(active(follower_root.path(), "copy").contains(&ghost));
    let started = Instant::now();
    while active(follower_root.path(), "copy").contains(&ghost) {
        assert!(started.elapsed() < Duration::from_secs(60), "{ghost} kept");
        std::thread::sleep(Duration::from_millis(200));
    }
    // A stop ends the follow's entry: no read serves it again.
    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/copy/_stop",
        Some("{}"),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    // A stop removes the entry, in the stop's own answer.
    assert!(!named(follower_root.path(), "copy"), "entry removed");
}

#[test]
fn a_follow_whose_first_copy_fails_ends_its_registry_entry() {
    let (leader_root, follower_root) =
        (TempDir::new("stream-fail-l"), TempDir::new("stream-fail-f"));
    super::replication_follow::leader(leader_root.path());
    // The leader's packed segment files are gone: its manifests still read,
    // the first copy cannot.
    let packs = leader_root.path().join("packs");
    for file in walk(&packs) {
        if file
            .parent()
            .is_some_and(|d| d.to_string_lossy().contains("e="))
        {
            std::fs::remove_file(&file).expect("removes");
        }
    }
    let node = follower(follower_root.path(), leader_root.path(), &[]);
    let r = start_follow(&node, "copy", "east", "logs");
    assert_eq!(r.status, 200, "{}", r.text());
    let failed = wait_until(&node, "copy", |s| s["status"] == "FAILED");
    assert!(failed["reason"].is_string(), "{failed}");
    // The record says failed first; its entry is removed right after.
    let started = Instant::now();
    while named(follower_root.path(), "copy") {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "copy still active"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Every file under `p`.
fn walk(p: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(p).expect("dir").flatten() {
        let path = e.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[test]
fn a_first_copy_left_by_a_process_that_is_gone_is_taken_over_and_reaches_syncing() {
    use oss_node::writer::migrate::follow::{self, State};
    let (leader_root, follower_root) =
        (TempDir::new("stream-take-l"), TempDir::new("stream-take-f"));
    let (leader, node) = pair(
        leader_root.path(),
        follower_root.path(),
        r#","serverless.replication.registry_read_millis":10000"#,
    );
    let r = start_follow(&node, "copy", "east", "logs");
    assert_eq!(r.status, 200, "{}", r.text());
    wait_status(&node, "copy", "SYNCING");
    wait_count(&node, "copy", 20, Duration::from_secs(30));
    let store = oss_blob::FsStore::new(follower_root.path()).expect("opens");
    let (mine, at) = follow::read(&store, "", "copy")
        .expect("reads")
        .expect("a record");
    assert!(mine.node.is_some() && mine.ephemeral.is_some(), "{mine:?}");
    // The record as a process that died in its first copy left it, long ago;
    // the leader moved on since.
    let mut left = mine.clone();
    left.state = State::Bootstrapping;
    left.ephemeral = Some("a-process-gone".into());
    left.started_millis = 1;
    assert!(
        follow::swap(&store, "", at, &left)
            .expect("writes")
            .is_some()
    );
    index_docs(&leader, 20, 25);
    wait_status(&node, "copy", "SYNCING");
    let (taken, _) = follow::read(&store, "", "copy")
        .expect("reads")
        .expect("a record");
    assert_eq!(
        (&taken.node, &taken.ephemeral),
        (&mine.node, &mine.ephemeral)
    );
    assert_eq!(taken.started_millis, 1);
    // Only a takeover writes the time it claimed the copy.
    assert!(taken.claimed_millis.is_some(), "{taken:?}");
    wait_count(&node, "copy", 25, Duration::from_secs(60));
}
