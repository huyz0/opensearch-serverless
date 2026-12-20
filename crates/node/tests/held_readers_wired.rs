//! docs/specs/reader-held-shards: after its writer crashes, every node that
//! has a shard open hears of the new writer's commits, ranked or not, in a
//! booted cluster.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

mod suite_rig;

use std::time::{Duration, Instant};

use suite_rig::{Cluster, wait_for};

const TTL_MS: u64 = 3_000;
const NODES: usize = 5;

fn write(cluster: &Cluster, slot: usize, id: &str) {
    let body = format!("{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n");
    let r = cluster.call(slot, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(
        r.status == 200 && r.text().contains("\"errors\":false"),
        "{}",
        r.text()
    );
}

fn total(cluster: &Cluster, slot: usize) -> u64 {
    let r = cluster.call(
        slot,
        "POST",
        "/logs/_search",
        Some(r#"{"query":{"match_all":{}},"size":0,"track_total_hits":true}"#),
    );
    r.text()
        .split_once("\"value\":")
        .and_then(|(_, rest)| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
                .parse()
                .ok()
        })
        .unwrap_or(0)
}

// AC-7
#[test]
fn every_node_with_the_shard_open_hears_the_new_writers_commit_after_a_crash() {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    // The push is the freshness path with the overlay off.
    cluster.set("OSS_TAIL_OVERLAY", "false");
    for n in 1..=NODES {
        cluster.add(&format!("n{n}"));
    }
    wait_for("every node sees all", 30, || {
        (0..NODES).all(|s| cluster.nodes_seen(s) == NODES as u64)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    let made = cluster.call(
        0,
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    write(&cluster, 0, "a");
    let first = cluster.owner_slot("logs", 0).expect("an owner");
    for slot in 0..NODES {
        assert_eq!(total(&cluster, slot), 1, "first search on node {slot}");
    }
    cluster.kill(first);
    let live = cluster.live();
    wait_for("every live node sees the crash", 30, || {
        live.iter()
            .all(|s| cluster.nodes_seen(*s) == (NODES - 1) as u64)
    });
    // Through the node write routing names now, which takes the shard. A
    // write through another node can reach the routed writer before it has
    // taken over: refused there, the sending node takes the shard itself, and
    // the readers, which told the routed writer, hear of that holder only
    // once a write through a third node teaches the routed writer, or at
    // their next reminder (docs/specs/reader-held-shards, Risks).
    let routed = cluster.ism_owner_slot("logs").expect("a routed writer");
    write(&cluster, routed, "b");
    for slot in live {
        let started = Instant::now();
        while total(&cluster, slot) != 2 {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "node {slot} never counted the write after the crash: node {first} crashed, \
                 {:?} holds the shard now",
                cluster.owner_id("logs", 0)
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
