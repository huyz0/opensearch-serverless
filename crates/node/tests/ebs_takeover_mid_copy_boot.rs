//! docs/specs/stock-ebs AC-20, in the serverless fleet: the writer of an
//! `ebs` shard is lost while its holders copy its next commit from it. Each
//! holder is left with an unfinished set over the generation the register
//! holds, and the one that takes the shard keeps the published commit
//! beside it, not joined with it, then writes on.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use std::sync::Arc;

use ebs_rig::{count, stats, until, zoned};
use oss_blob::{BlobStore, FsStore};
use oss_node::boot::Node;
use oss_testkit::TempDir;

fn bulk(node: &Node, body: &str) -> (bool, String) {
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    let text = reply.text();
    (
        reply.status == 200 && text.contains("\"errors\":false"),
        text,
    )
}

fn one(id: &str) -> String {
    format!("{{\"index\":{{\"_index\":\"mid\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n")
}

/// The number after `"key":` in the `name` part of `text`, 0 without it.
fn in_part(text: &str, name: &str, key: &str) -> u64 {
    text.find(&format!("\"{name}\":{{"))
        .and_then(|at| count(&text[at..], key))
        .unwrap_or(0)
}

/// Sets cluster setting `key` to `value` through `node`.
fn cluster_set(node: &Node, key: &str, value: &str) {
    let body = format!(r#"{{"persistent":{{"{key}":"{value}"}}}}"#);
    let set = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
}

/// About 2 MB of documents whose text does not compress.
fn incompressible(docs: usize) -> String {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut body = String::new();
    for i in 1..=docs {
        let mut text = String::with_capacity(1_000);
        for _ in 0..62 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            text.push_str(&format!("{seed:016x}"));
        }
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"mid\",\"_id\":\"d{i}\"}}}}\n{{\"t\":\"{text}\"}}\n"
        ));
    }
    body
}

// docs/specs/stock-ebs AC-20
#[test]
fn a_writer_lost_while_its_holders_copy_from_it_leaves_a_successor_that_takes_the_shard() {
    let dir = TempDir::new("ebs-takeover-mid-copy");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    // Two nodes in az2 and in az3: whichever writer is lost, any successor
    // has quorum log peers in two other zones or two in one, and no node
    // joins after.
    let fleet = [
        ("n1", "az1"),
        ("n2", "az2"),
        ("n3", "az2"),
        ("n4", "az3"),
        ("n5", "az3"),
    ];
    let mut nodes: Vec<Option<Node>> = fleet
        .into_iter()
        .map(|(id, zone)| Some(zoned(&store, dir.path(), id, zone)))
        .collect();
    let first = nodes[0].as_ref().expect("running");
    cluster_set(first, "serverless.storage.ebs.enabled", "true");
    // A copy on every node: whichever takes the shard held the published
    // commit.
    let every = r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off","index.serverless.copies.min":5}}"#;
    assert!(
        until(30, || support::request(
            first.addr(),
            "PUT",
            "/mid",
            Some(every.as_bytes())
        )
        .status
            == 200),
        "created"
    );
    assert!(until(60, || bulk(first, &one("1")).0), "never taken");
    let mut writer = None;
    assert!(
        until(60, || {
            let _ = support::request(first.addr(), "POST", "/mid/_refresh", None);
            let all: Vec<String> = nodes.iter().flatten().map(stats).collect();
            writer = all
                .iter()
                .position(|s| count(s, "own_kept").is_some_and(|n| n > 0));
            let held = all
                .iter()
                .enumerate()
                .filter(|(i, s)| Some(*i) != writer && in_part(s, "holder", "confirmed") > 0)
                .count();
            writer.is_some() && held == 4
        }),
        "no writer kept and four holders confirmed"
    );
    let writer = writer.expect("a writer");
    let addr = nodes[writer].as_ref().expect("running").addr();
    // Holders copy slowly from now: the next commit takes minutes, and the
    // writer waits for them past its loss.
    cluster_set(first, "serverless.copies.confirm_timeout_millis", "15000");
    cluster_set(first, "indices.replication.max_bytes_per_sec", "16kb");
    assert!(
        until(30, || nodes.iter().flatten().all(|n| n
            .copy_rates()
            .is_some_and(|(_, holder)| holder == 16 << 10))),
        "the holders' rate is followed"
    );
    let survivors: Vec<usize> = (0..nodes.len()).filter(|i| *i != writer).collect();
    let kept: Vec<u64> = survivors
        .iter()
        .map(|i| {
            in_part(
                &stats(nodes[*i].as_ref().expect("running")),
                "holder",
                "confirmed",
            )
        })
        .collect();
    let asked = count(&stats(nodes[writer].as_ref().expect("running")), "calls").unwrap_or(0);
    let (ok, text) = bulk(
        nodes[writer].as_ref().expect("running"),
        &incompressible(2_000),
    );
    assert!(ok, "{text}");
    // The writer's refresh asks its holders to copy the new commit from
    // it; it is lost once it asked all four and none has kept it.
    let refresh = std::thread::spawn(move || {
        let _ = support::request(addr, "POST", "/mid/_refresh", None);
    });
    assert!(
        until(30, || {
            let sent = count(&stats(nodes[writer].as_ref().expect("running")), "calls");
            sent.is_some_and(|n| n >= asked + 4)
        }),
        "the writer asked every holder"
    );
    // Over loopback each holder pins the ask at once, then copies for
    // minutes.
    std::thread::sleep(std::time::Duration::from_millis(500));
    let still: Vec<u64> = survivors
        .iter()
        .map(|i| {
            in_part(
                &stats(nodes[*i].as_ref().expect("running")),
                "holder",
                "confirmed",
            )
        })
        .collect();
    assert_eq!(still, kept, "no holder kept the new commit");
    nodes[writer].take().expect("running").crash();
    let _ = refresh.join();
    let survivor = nodes.iter().flatten().next().expect("a survivor");
    cluster_set(survivor, "indices.replication.max_bytes_per_sec", "0");
    // Four nodes are left: four copies.
    let fewer = r#"{"index.serverless.copies.min":4}"#;
    let set = support::request(
        survivor.addr(),
        "PUT",
        "/mid/_settings",
        Some(fewer.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert!(
        until(90, || bulk(survivor, &one("last")).0),
        "never taken over: {}",
        bulk(survivor, &one("last")).1
    );
    let docs = || {
        let _ = support::request(survivor.addr(), "POST", "/mid/_refresh", None);
        let text = support::request(survivor.addr(), "GET", "/mid/_count", None).text();
        count(&text, "count")
    };
    assert!(
        until(30, || docs() == Some(2_002)),
        "every acknowledged document: {:?}",
        docs()
    );
}
