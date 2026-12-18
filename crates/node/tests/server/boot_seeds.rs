//! docs/specs/membership-seeds: a node with the `seeds` provider takes its
//! first fleet view from a seed over the real transport, not the store, and
//! then sees the whole fleet as any node does.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: counts and sums of small test numbers.
#![allow(clippy::arithmetic_side_effects)]

use std::time::{Duration, Instant};

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &str, id: &str, seeds: Option<&str>) -> Node {
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_MEMBERSHIP_PROVIDER" if seeds.is_some() => "seeds",
                "OSS_DISCOVERY_SEED_HOSTS" => seeds?,
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The store requests of `op` a node has made, from its metrics.
fn requests(node: &Node, op: &str) -> f64 {
    let reply = support::request(node.addr(), "GET", "/_prometheus/metrics", None);
    assert_eq!(reply.status, 200, "{}", reply.text());
    let prefix = format!("oss_s3_requests_total{{op=\"{op}\"}} ");
    reply
        .text()
        .lines()
        .find_map(|l| l.strip_prefix(prefix.as_str()))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0.0)
}

fn members(node: &Node) -> usize {
    let nodes = support::request(node.addr(), "GET", "/_cat/nodes", None);
    assert_eq!(nodes.status, 200, "{}", nodes.text());
    nodes.text().lines().count()
}

/// Three nodes on the store's leases, then a joiner seeded with one of
/// them (or none): the joiner's store GETs once started, and whether it
/// knew the fleet before any refresh period passed.
fn join(seeded: bool) -> (f64, usize) {
    let dir = TempDir::new("boot-seeds");
    let root = dir.path().display().to_string();
    let fleet: Vec<Node> = ["a1", "b2", "c3"]
        .iter()
        .map(|id| boot(&root, id, None))
        .collect();
    let started = Instant::now();
    while fleet.iter().any(|n| members(n) < 3) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "fleet never formed"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // One seed that answers, one with nothing listening, so a joiner that
    // picks the dead one first still finds the fleet.
    let dead = std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("a free port");
    let seeds = format!("{},{dead}", fleet[1].transport_addr());
    let joiner = boot(&root, "d4", seeded.then_some(seeds.as_str()));
    let gets = requests(&joiner, "get");
    let known = members(&joiner);
    // Any way it came, the joiner sees the fleet, and the fleet the joiner.
    let started = Instant::now();
    while fleet.iter().chain([&joiner]).any(|n| members(n) < 4) {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the joiner and the fleet never saw each other"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    (gets, known)
}

#[test]
fn a_seeded_joiner_takes_its_first_view_from_a_seed_not_the_store() {
    let (plain_gets, plain_known) = join(false);
    let (seeded_gets, seeded_known) = join(true);
    println!(
        "MEASURE joiner store GETs at start: {plain_gets} reading the store, {seeded_gets} seeded"
    );
    assert_eq!(plain_known, 4, "a store read lists the fleet");
    assert_eq!(seeded_known, 4, "a seed's view lists the fleet");
    // The store read a joiner skips: the members index and three leases.
    assert!(
        plain_gets - seeded_gets >= 4.0,
        "seeded {seeded_gets} GETs against {plain_gets} reading the store"
    );
}
