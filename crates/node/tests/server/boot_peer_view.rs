//! docs/specs/peer-view: nodes that take the fleet view from a peer read the
//! store less than nodes that do not, and still see the whole fleet.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: counts and sums of small test numbers.
#![allow(clippy::arithmetic_side_effects)]

use std::time::{Duration, Instant};

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &str, id: &str, peer_view: bool) -> Node {
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                // A tick (at most 5 s) shorter than the 10 s refresh period,
                // as at the shipped 60 s: with a tick as long as the period a
                // pulled view is mostly too old to keep every copy to the
                // next refresh, and is refused for the store.
                "OSS_LEASE_TTL_MS" => "30000",
                "OSS_LEASE_PEER_VIEW" if peer_view => "true",
                // Off set explicitly: on is the default.
                "OSS_LEASE_PEER_VIEW" => "false",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The store GETs a node has made, from its metrics.
fn gets(node: &Node) -> f64 {
    let reply = support::request(node.addr(), "GET", "/_prometheus/metrics", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    reply
        .text()
        .lines()
        .find_map(|l| l.strip_prefix("oss_s3_requests_total{op=\"get\"} "))
        .and_then(|v| v.trim().parse().ok())
        .expect("a get count")
}

/// The GETs the second and third node make in a window, the fleet running.
fn window(peer_view: bool) -> f64 {
    let dir = TempDir::new("boot-peer-view");
    let root = dir.path().display().to_string();
    let a = boot(&root, "a1", false);
    let b = boot(&root, "b2", peer_view);
    let c = boot(&root, "c3", peer_view);
    let started = Instant::now();
    // Each sees the others before the window starts.
    while [&a, &b, &c].iter().any(|n| {
        let nodes = support::request(n.addr(), "GET", "/_cat/nodes", None);
        nodes.status != 200 || nodes.text().lines().count() < 3
    }) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "fleet never formed"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let before = gets(&b) + gets(&c);
    std::thread::sleep(Duration::from_secs(20));
    let used = gets(&b) + gets(&c) - before;
    // Whatever the views came from, each node still sees the whole fleet.
    for node in [&a, &b, &c] {
        let nodes = support::request(node.addr(), "GET", "/_cat/nodes", None);
        assert_eq!(nodes.text().lines().count(), 3, "{}", nodes.text());
    }
    used
}

#[test]
fn a_node_taking_its_view_from_a_peer_reads_the_store_less() {
    let without = window(false);
    let with = window(true);
    println!("MEASURE GETs of two nodes in 20 s: {without} without, {with} with peer view");
    assert!(
        with < without,
        "peer view {with} GETs against {without} without"
    );
}
