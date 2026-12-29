//! docs/specs/ebs-accept EA-iii-b (AC-7, writer takeover): after the writer
//! of an `ebs` shard is killed, its successor keeps the published commit
//! from the nodes holding it before it opens, restores it from its own
//! local copies, and its first publish keeps only what it adds: its own
//! copy reads nothing from the object store. A node with no copy searches
//! such a shard from its holders alone (EA-iv).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

/// Node `id` in `zone` of a fleet whose holders confirm copies, store at `root/store`; 6 s
/// leases (at 3 s a renewal's fsync under CI load had a node refuse its keeps `NotValid`).
fn zoned(store: &Arc<dyn BlobStore>, root: &Path, id: &str, zone: &str) -> Node {
    zoned_with(store, root, id, zone, &[])
}

/// [`zoned`], with `extra` node settings besides.
fn zoned_with(
    store: &Arc<dyn BlobStore>,
    root: &Path,
    id: &str,
    zone: &str,
    extra: &[(&str, &str)],
) -> Node {
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(Arc::clone(store), "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                (
                    "cluster.routing.allocation.awareness.attributes",
                    Some("zone"),
                ),
                ("serverless.lease.ttl_millis", Some("6000")),
                ("serverless.copies.holder.enabled", Some("true")),
                ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
                (
                    "serverless.wal.node_log.quorum.ack_timeout_millis",
                    Some("1000"),
                ),
                ("serverless.wal.node_log.quorum.enabled", Some("true")),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some("true"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
    let copies = root.join(format!("copies-{id}")).display().to_string();
    let root = root.join("store").display().to_string();
    let lookup = |key: &str| match key {
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        // Room for every shard's sets on a node that writes some shards and
        // holds the others' copies while refreshes outpace merges: at 1,000
        // (700 pinned) a slow run filled the pins' share and every own keep
        // was refused as no room.
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("10000".to_owned()),
        "OSS_NODE_ID" => Some(id.to_owned()),
        "OSS_NODE_ATTR_ZONE" => Some(zone.to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("100".to_owned()),
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        other => extra
            .iter()
            .find(|(k, _)| *k == other)
            .map(|(_, v)| (*v).to_owned()),
    };
    let config = seed::node_config(lookup);
    start(&config).expect("starts")
}

/// Whether `check` holds within `secs` seconds, asked every 200 ms.
fn until(secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if check() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn bulk(node: &Node, index: &str, id: &str) -> (bool, String) {
    let body = format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n");
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    let text = reply.text();
    (
        reply.status == 200 && text.contains("\"errors\":false"),
        text,
    )
}

fn stats(node: &Node) -> String {
    support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text()
}

/// The number after `"key":` in `text`.
fn count(text: &str, key: &str) -> Option<u64> {
    let at = text.find(&format!("\"{key}\":"))? + key.len() + 3;
    text[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// The object after `"name":` in `text`, up to its matching brace.
fn part<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let at = text.find(&format!("\"{name}\":{{"))? + name.len() + 3;
    let mut depth = 0usize;
    for (i, c) in text[at..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 1 => return Some(&text[at..=at + i]),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The shards node `node`'s holdings record names.
fn recorded(root: &Path, node: &str) -> Vec<String> {
    let state = oss_blob::state::BlobState::new(Arc::new(FsStore::new(root).unwrap()));
    let mut found = Vec::new();
    oss_cluster::holdings::Holdings::read(&state, "", node, &mut |s| found.push(s.to_owned()))
        .unwrap();
    found
}

// docs/specs/ebs-accept AC-7 (EA-iii-b)
#[test]
fn a_successor_opens_an_ebs_shard_from_its_holders_and_keeps_only_what_it_adds() {
    let dir = TempDir::new("ebs-takeover");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let mut nodes: Vec<Option<Node>> = (1..=3)
        .map(|i| {
            Some(zoned(
                &store,
                dir.path(),
                &format!("n{i}"),
                &format!("az{i}"),
            ))
        })
        .collect();
    let first = nodes[0].as_ref().expect("running");
    let on = r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#;
    let set = support::request(
        first.addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert!(
        until(30, || support::request(
            first.addr(),
            "PUT",
            "/taken",
            Some(EBS.as_bytes())
        )
        .status
            == 200),
        "created"
    );
    assert!(until(60, || bulk(first, "taken", "1").0), "never taken");
    let got = support::request(first.addr(), "GET", "/taken/_settings", None).text();
    let at = got.find(r#""uuid":""#).expect("uuid") + 8;
    let uuid = got[at..].split('"').next().expect("closed").to_owned();
    // The writer kept its own copy and another node holds the commit.
    let mut writer = None;
    assert!(
        until(60, || {
            let _ = support::request(first.addr(), "POST", "/taken/_refresh", None);
            let all: Vec<String> = nodes.iter().flatten().map(stats).collect();
            writer = all
                .iter()
                .position(|s| count(s, "own_kept").is_some_and(|n| n > 0));
            let held = all.iter().enumerate().any(|(i, s)| {
                Some(i) != writer
                    && part(s, "holder")
                        .and_then(|h| count(h, "confirmed"))
                        .is_some_and(|n| n > 0)
            });
            writer.is_some() && held
        }),
        "no writer kept and no holder confirmed"
    );
    let writer = writer.expect("a writer");
    nodes[writer].take().expect("running").crash();
    // A node in the dead writer's zone, so three zones hold quorum replicas.
    let zone = writer + 1;
    nodes.push(Some(zoned(&store, dir.path(), "n4", &format!("az{zone}"))));
    let survivor = nodes.iter().flatten().next().expect("a survivor");
    assert!(
        until(90, || bulk(survivor, "taken", "2").0),
        "never taken over: {}",
        bulk(survivor, "taken", "2").1
    );
    let mut successor = None;
    assert!(
        until(60, || {
            let _ = support::request(survivor.addr(), "POST", "/taken/_refresh", None);
            // metadata-on-state AC-51: the take claimed the register first.
            successor = nodes.iter().flatten().map(stats).find(|s| {
                count(s, "taken_kept").is_some_and(|n| n > 0)
                    && count(s, "own_kept").is_some_and(|n| n > 0)
                    && count(s, "claims").is_some_and(|n| n > 0)
            });
            successor.is_some()
        }),
        "no successor kept the commit from holders, claimed and kept its own: {:?}",
        nodes.iter().flatten().map(stats).collect::<Vec<_>>()
    );
    // Its own keep reads nothing from the object store: a missing base is refused, not read.
    let text = successor.expect("a successor");
    assert!(part(&text, "local").is_some(), "local part: {text}");
    // The restored commit is served under the successor's publish: both
    // documents count.
    let docs = || {
        let _ = support::request(survivor.addr(), "POST", "/taken/_refresh", None);
        let text = support::request(survivor.addr(), "GET", "/taken/_count", None).text();
        count(&text, "count")
    };
    assert!(
        until(30, || docs() == Some(2)),
        "both documents: {:?}",
        docs()
    );
    assert!(
        (1..=4).any(|i| {
            let name = format!("n{i}");
            i != writer + 1 && recorded(&root, &name).iter().any(|l| l.starts_with(&uuid))
        }),
        "a live node records the shard"
    );
    // AC-5 (EA-vii): neither the first writer's publishes nor the successor's
    // put a segment object in the bucket.
    assert_eq!(
        support::segment_objects(&root, "taken"),
        Vec::<String>::new(),
        "no segment object"
    );
}

/// Removes every segment blob of `index` from the store at `root`, keeping
/// its registers and the lock files a live node may hold. A gated `ebs`
/// publish uploads none, so there may be none: only a commit published
/// before the writer's copy gate was installed is uploaded.
fn drop_segment_blobs(root: &Path, index: &str) {
    for blob in support::segment_objects(root, index) {
        match std::fs::remove_file(&blob) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => panic!("{blob}: {e}"),
            _ => {}
        }
    }
}

// docs/specs/ebs-accept AC-7 (EA-iii-c, hand-over)
#[test]
fn a_shard_handed_to_a_joiner_is_kept_from_holders_and_read_from_local_copies() {
    let dir = TempDir::new("ebs-hand-over");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let back = [("OSS_HAND_BACK", "true")];
    let nodes: Vec<Node> = (1..=3)
        .map(|i| {
            zoned_with(
                &store,
                dir.path(),
                &format!("n{i}"),
                &format!("az{i}"),
                &back,
            )
        })
        .collect();
    let first = &nodes[0];
    let on = r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#;
    let set = support::request(
        first.addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    let create = r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off","index.number_of_shards":6}}"#;
    assert!(
        until(30, || support::request(
            first.addr(),
            "PUT",
            "/moved",
            Some(create.as_bytes())
        )
        .status
            == 200),
        "created"
    );
    let written = std::cell::Cell::new(0usize);
    let write = |node: &Node, n: usize| {
        let mut ok = true;
        for _ in 0..n {
            let id = format!("d{}", written.get());
            if bulk(node, "moved", &id).0 {
                written.set(written.get() + 1);
            } else {
                ok = false;
            }
        }
        ok
    };
    assert!(until(60, || write(first, 1)), "never taken");
    assert!(until(60, || write(first, 30)), "writes");
    assert!(
        until(60, || {
            let _ = support::request(first.addr(), "POST", "/moved/_refresh", None);
            nodes
                .iter()
                .map(stats)
                .any(|s| count(&s, "own_kept").is_some_and(|n| n > 0))
        }),
        "no writer kept its own copy"
    );
    // The object store no longer holds a segment of the index: a shard
    // handed over opens only if every byte comes from node disks.
    let before = written.get();
    drop_segment_blobs(&root, "moved");
    // A joiner placement names for some of the busy shards: their holders
    // prepare it and hand them over.
    let joiner = zoned_with(&store, dir.path(), "n4", "az1", &back);
    let joiner = &joiner;
    let mut seen = String::new();
    assert!(
        until(120, || {
            let _ = write(first, 6);
            let _ = support::request(first.addr(), "POST", "/moved/_refresh", None);
            seen = stats(joiner);
            count(&seen, "standby_kept").is_some_and(|n| n > 0)
                && count(&seen, "taken_kept").is_some_and(|n| n > 0)
                && count(&seen, "own_kept").is_some_and(|n| n > 0)
        }),
        "no shard handed over warm and kept from holders: {seen}"
    );
    assert_eq!(count(&seen, "standby_refused"), Some(0), "{seen}");
    // Every document written before the blobs went is served by its
    // writer, the joiner's shards included (a realtime get reads the
    // writer's restored directory). A shard still moving answers a
    // retryable 503 for a while, asked again; any other answer is final.
    let missing: Vec<String> = (0..before)
        .filter_map(|i| {
            let path = format!("/moved/_doc/d{i}?realtime=true");
            let mut got = None;
            let _ = until(30, || {
                let answer = support::request(first.addr(), "GET", &path, None);
                let moving = answer.status == 503;
                got = Some(answer);
                !moving
            });
            let got = got.expect("asked once at least");
            (!(got.status == 200 && got.text().contains("\"found\":true")))
                .then(|| format!("d{i}: {} {}", got.status, got.text()))
        })
        .collect();
    assert!(missing.is_empty(), "not served: {missing:?}");
}

// docs/specs/ebs-accept AC-7 (EA-iv, reads)
#[test]
fn a_node_with_no_copy_searches_an_ebs_shard_from_holders_and_answers_503_once_none_is_left() {
    let dir = TempDir::new("ebs-reads");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let nodes: Vec<Node> = (1..=3)
        .map(|i| zoned(&store, dir.path(), &format!("n{i}"), &format!("az{i}")))
        .collect();
    let first = &nodes[0];
    let on = r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#;
    let set = support::request(
        first.addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert!(
        until(30, || support::request(
            first.addr(),
            "PUT",
            "/read",
            Some(EBS.as_bytes())
        )
        .status
            == 200),
        "created"
    );
    assert!(until(60, || bulk(first, "read", "d0").0), "never taken");
    for i in 1..20 {
        assert!(
            until(30, || bulk(first, "read", &format!("d{i}")).0),
            "write {i}"
        );
    }
    // Published once its writer and a holder keep it.
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    assert!(
        until(60, || support::request(
            first.addr(),
            "POST",
            "/read/_refresh",
            None
        )
        .text()
            == ok),
        "the refresh published"
    );
    // The object store no longer holds a segment of the index.
    drop_segment_blobs(&root, "read");
    let reader = zoned(&store, dir.path(), "n4", "az1");
    let mut seen = String::new();
    assert!(
        until(60, || {
            seen = support::request(reader.addr(), "GET", "/read/_count", None).text();
            seen.contains(r#""count":20"#)
        }),
        "not counted from holders: {seen}"
    );
    let found = support::request(reader.addr(), "GET", "/read/_search?q=n:1", None);
    assert_eq!(found.status, 200, "{}", found.text());
    assert!(found.text().contains(r#""value":20"#), "{}", found.text());
    let reads = stats(&reader);
    let on_disks = part(&reads, "on_disks_reads").expect("read from holders");
    assert!(
        count(on_disks, "bytes").is_some_and(|n| n > 0),
        "{on_disks}"
    );
    // Its copier copies the extents from peers too, never failing for want
    // of the object store's copy.
    let mut copies = None;
    assert!(
        until(30, || {
            copies = reader.copy_stats();
            // Every queued extent ended one way or another.
            copies.is_some_and(|c| {
                c.copied > 0 && c.copied + c.failed + c.refused + c.corrupt + c.stale >= c.queued
            })
        }),
        "nothing copied: {copies:?}"
    );
    assert_eq!(copies.expect("copies").failed, 0, "{copies:?}");
    // With every node holding it gone, a node with no copy answers a
    // retryable 503 instead of reading the object store.
    drop(reader);
    drop(nodes);
    let alone = zoned(&store, dir.path(), "n5", "az1");
    let mut refused = (0, String::new());
    assert!(
        until(30, || {
            let got = support::request(alone.addr(), "GET", "/read/_count", None);
            refused = (got.status, got.text());
            refused.0 == 503
        }),
        "{refused:?}"
    );
    assert!(
        refused.1.contains("no_shard_available_action_exception"),
        "{refused:?}"
    );
}
