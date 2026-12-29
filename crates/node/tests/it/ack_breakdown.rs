//! How long a write takes to be acknowledged, sent to the node that owns the
//! shard and sent to another node that forwards it: the difference is the
//! forward hop, the rest is the log window and the log PUT. Three in-process
//! nodes over the emulated store (with its request latency), one shard.
//! Provisional.
//!
//! By hand: `cargo test -p oss-node --features reader,writer,coordinator
//! --test it ack_breakdown:: -- --ignored --nocapture`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use std::time::{Duration, Instant};

use suite_rig::{Cluster, wait_for};

const WRITES: u32 = 150;

fn one_doc(id: u32) -> String {
    format!("{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id}}}\n")
}

/// The p50 and p99 of `WRITES` single-document bulks sent to `slot`.
fn times(cluster: &Cluster, slot: usize, first: u32) -> (Duration, Duration) {
    let mut taken = Vec::new();
    for id in first..first.saturating_add(WRITES) {
        let sent = Instant::now();
        let r = cluster.call(slot, "POST", "/_bulk", Some(&one_doc(id)));
        assert!(r.text().contains("\"errors\":false"), "{}", r.text());
        taken.push(sent.elapsed());
        std::thread::sleep(Duration::from_millis(13));
    }
    taken.sort();
    let last = taken.len().saturating_sub(1);
    let at = |q: usize| {
        taken
            .get((taken.len().saturating_mul(q) / 100).min(last))
            .copied()
            .unwrap_or_default()
    };
    (at(50), at(99))
}

#[test]
#[ignore = "three nodes and a minute; run by hand"]
fn an_ack_sent_to_the_owner_and_to_a_forwarding_node() {
    let Some(mut cluster) = Cluster::new(60_000, 4, false) else {
        return;
    };
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    wait_for("every node sees three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    let made = cluster.call(
        0,
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":1}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    for id in 0..5 {
        let r = cluster.call(0, "POST", "/_bulk", Some(&one_doc(id)));
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let owner = cluster.owner_slot("logs", 0).expect("an owner");
    let other = (owner + 1) % 3;
    let direct = times(&cluster, owner, 1_000);
    let forwarded = times(&cluster, other, 2_000);
    eprintln!("to the owner:      p50 {:?}, p99 {:?}", direct.0, direct.1);
    eprintln!(
        "via another node:  p50 {:?}, p99 {:?}",
        forwarded.0, forwarded.1
    );
}
