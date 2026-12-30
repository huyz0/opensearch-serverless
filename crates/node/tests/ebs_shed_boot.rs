//! docs/specs/ebs-accept AC-7 (EA-vi-d2): past the high disk mark, a
//! holder of an `ebs` shard whose object store holds no segment object
//! lets its copy go only after another node keeps the commit, the writer
//! never sheds its own, and every node still serves the shard.
//!
//! Three nodes in three zones (`ebs_rig`): the shard's writer, a holder
//! and a node holding nothing. Every disk is put past the high mark and
//! none at flood (free-byte marks no disk meets), so the holder, idle past
//! the shortest shed window, sheds copy-first.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use std::sync::atomic::Ordering;

use ebs_rig::{Fleet, count, ebs_fleet, recorded, stats, until};

/// Every disk past high, none at flood, and the shortest shed window.
const PAST_HIGH: &str = r#"{"persistent":{"cluster.routing.allocation.disk.threshold_enabled":true,"cluster.routing.allocation.disk.watermark.low":"2000000tb","cluster.routing.allocation.disk.watermark.high":"1000000tb","cluster.routing.allocation.disk.watermark.flood_stage":"1b","serverless.copies.shed_idle_after_millis":75000}}"#;

#[test]
fn past_high_an_ebs_holder_lets_its_copy_go_only_after_another_node_keeps_it() {
    // A 3 s lease leaves about 0.9 s for a renewal that a busy disk's
    // fsync can take whole: all three leases once lapsed together, the
    // writer's shard was released, and the old writer later shed its copy
    // as a holder. Nothing here waits on a lease running out.
    ebs_rig::LEASE_TTL_MILLIS.store(10_000, Ordering::Relaxed);
    let fleet = ebs_fleet(3);
    let (writer, holder) = (fleet.writer, fleet.holder);
    let other = (0..3)
        .find(|i| *i != writer && *i != holder)
        .expect("a third node");
    let node = |i: usize| fleet.nodes[i].as_ref().expect("running");
    let (other_id, _) = Fleet::name(other);
    assert!(
        !recorded(&fleet.root, &other_id)
            .iter()
            .any(|l| l.starts_with(&fleet.uuid)),
        "the third node holds nothing yet"
    );
    let set = support::request(
        node(writer).addr(),
        "PUT",
        "/_cluster/settings",
        Some(PAST_HIGH.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    // The holder, idle past the window, sheds after the third node keeps.
    assert!(
        until(180, || count(&stats(node(holder)), "copied_first")
            .is_some_and(|n| n > 0)),
        "never shed copy-first: {}",
        fleet.all_stats()
    );
    assert!(
        recorded(&fleet.root, &other_id)
            .iter()
            .any(|l| l.starts_with(&fleet.uuid)),
        "kept elsewhere before the shed: {}",
        fleet.all_stats()
    );
    // The holder let its copy go (taken back only once the third node's
    // own copy has been idle a whole window).
    assert_eq!(
        count(&stats(node(holder)), "held_on_disks"),
        Some(0),
        "{}",
        fleet.all_stats()
    );
    assert!(
        support::segment_objects(&fleet.root, "kept").is_empty(),
        "no segment object in the bucket"
    );
    assert!(
        !count(&stats(node(writer)), "copied_first").is_some_and(|n| n > 0),
        "the writer never sheds its own copy"
    );
    for i in 0..3 {
        let got = support::request(node(i).addr(), "GET", "/kept/_doc/1", None);
        assert!(
            got.text().contains(r#""found":true"#),
            "node {i}: {} {}",
            got.status,
            got.text()
        );
    }
}
