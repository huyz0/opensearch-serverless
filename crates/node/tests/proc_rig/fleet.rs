//! A loaded fleet of node processes for the heartbeat measurements: started
//! in a heartbeat mode, switched between modes, and its counts read. A test
//! file that has `proc_rig`, `load_rig` and `suite_rig` takes it by path.

// Each test file uses part of the rig.
#![allow(dead_code)]

use oss_blob::S3Op;

use crate::load_rig::INDEX;
use crate::proc_rig::{Proc, spawn};
use crate::suite_rig::{Cluster, wait_for};

pub const FLEET: usize = 12;

pub const TTL_MS: u64 = 60_000;

/// The heartbeat counts each node shows, in the order printed.
pub const STEPS: [&str; 5] = [
    "suspects",
    "held_fresh",
    "store_checks",
    "not_missed",
    "verdicts",
];

pub const OPS: [S3Op; 7] = [
    S3Op::Get,
    S3Op::GetRange,
    S3Op::Head,
    S3Op::Put,
    S3Op::Copy,
    S3Op::List,
    S3Op::Delete,
];

/// Every read and write the store counted under `prefix`.
pub fn under(cluster: &Cluster, prefix: &str) -> u64 {
    OPS.iter().map(|op| cluster.sent_under(*op, prefix)).sum()
}

pub fn number(text: &str, field: &str) -> Option<u64> {
    let (_, rest) = text.split_once(&format!("\"{field}\":"))?;
    rest.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// Each step's count on `node`, in [`STEPS`] order.
pub fn heartbeat_counts(node: &Proc) -> [u64; 5] {
    let stats = node.call("GET", "/_nodes/_local/stats/serverless_cost", None);
    assert_eq!(stats.status, 200, "{}", stats.text());
    let text = stats.text();
    let (_, heartbeat) = text
        .split_once("\"heartbeat\":")
        .expect("the cost section has heartbeat counts");
    STEPS.map(|step| number(heartbeat, step).expect("a count"))
}

/// The reasons a node counts its members register reads by, in the order
/// printed.
pub const REASONS: [&str; 13] = [
    "writer", "run_down", "unheld", "named", "dead", "reap", "direct", "revoke", "own", "forget",
    "index", "digest", "verdict",
];

/// Each reason's count of `node`'s members register reads, in [`REASONS`]
/// order.
pub fn lease_reads(node: &Proc) -> [u64; 13] {
    let stats = node.call("GET", "/_nodes/_local/stats/serverless_cost", None);
    assert_eq!(stats.status, 200, "{}", stats.text());
    let text = stats.text();
    let (_, reads) = text
        .split_once("\"lease_reads\":")
        .expect("the cost section has lease reads");
    let object = reads.split_once('}').map_or(reads, |(o, _)| o);
    assert_eq!(
        object.matches("\":").count(),
        REASONS.len(),
        "every reason the node counts is printed: {object}"
    );
    REASONS.map(|why| number(reads, why).expect("a count"))
}

/// [`boot_fleet_of`] with [`FLEET`] nodes.
pub fn boot_fleet(on: bool, peer_view: bool) -> (Cluster, Vec<String>, Vec<Proc>) {
    boot_fleet_of(FLEET, on, peer_view)
}

/// A fleet of `size` node processes in three zones over one emulated
/// store, the heartbeat `on` or off and the peer view as `peer_view`, every
/// node seeing the fleet, the index made and every lease showing the mode.
pub fn boot_fleet_of(size: usize, on: bool, peer_view: bool) -> (Cluster, Vec<String>, Vec<Proc>) {
    let cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    cluster.put_setting("serverless.lease.peer_view", &peer_view.to_string());
    put_mode(&cluster, on);
    let ids: Vec<String> = (0..size).map(|i| format!("p{i}")).collect();
    let nodes: Vec<Proc> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| spawn(&cluster, id, ["a", "b", "c"][i % 3]))
        .collect();
    wait_for("every node sees the fleet", 90, || {
        nodes.iter().all(|n| {
            number(
                &n.call("GET", "/_cluster/health", None).text(),
                "number_of_nodes",
            ) == Some(size as u64)
        })
    });
    let made = nodes[0].call("PUT", "/load", Some(INDEX));
    assert_eq!(made.status, 200, "{}", made.text());
    wait_mode(&cluster, &ids, on);
    (cluster, ids, nodes)
}

/// Turns the heartbeat `verdict` and the zone verdict on, or both off.
pub fn put_mode(cluster: &Cluster, on: bool) {
    cluster.put_setting(
        "serverless.lease.heartbeat",
        if on { "verdict" } else { "off" },
    );
    cluster.put_setting(
        "serverless.lease.heartbeat.zone_verdict",
        if on { "true" } else { "false" },
    );
}

/// Waits until every lease shows the mode: a node says it answers
/// heartbeats at its first renewal after it reads the mode.
pub fn wait_mode(cluster: &Cluster, ids: &[String], on: bool) {
    wait_for("every lease shows the mode", 90, || {
        ids.iter().all(|id| {
            cluster
                .register_text(&format!("cluster/members/lease-{id}"))
                .is_some_and(|l| l.contains("\"heartbeat\"") == on)
        })
    });
}
