//! docs/specs/ebs-health AC-9: booted, three zones, an `ebs` index whose
//! object store holds no segment object. With its writer and every holder
//! of its shard stopped, the repair walks on the nodes left find no copy,
//! index and cluster health turn red, and a write is refused with 503;
//! once a holder starts again over its disk, health is no longer red.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use ebs_rig::{ebs_fleet, until};

/// The status a health answer gives.
fn status(body: &str) -> &str {
    let at = body.find(r#""status":""#).map_or(body.len(), |a| a + 10);
    body[at..].split('"').next().unwrap_or("")
}

// docs/specs/ebs-health AC-9
#[test]
fn with_every_copy_of_a_shard_stopped_health_turns_red_and_writes_are_refused() {
    let mut f = ebs_fleet(4);
    let (writer, holder) = (f.writer, f.holder);
    let survivor = (0..4).find(|i| *i != writer && *i != holder).unwrap();
    let addr = f.nodes[survivor].as_ref().expect("running").addr();
    let health = |target: &str| support::request(addr, "GET", target, None).text();
    // Before: the leases say a node keeps the index, and it is not red.
    assert!(
        until(30, || health("/_cluster/health")
            .contains(r#""ebs_indices_present":true"#)),
        "{}",
        health("/_cluster/health")
    );
    let scoped = health("/_cluster/health/kept?level=indices");
    assert!(scoped.contains(r#""storage_mode":"ebs""#), "{scoped}");
    assert_ne!(status(&scoped), "red", "{scoped}");

    // Every copy stopped: the walks on the nodes left find none.
    for i in [writer, holder] {
        f.nodes[i].take().expect("running").crash();
    }
    assert!(
        until(120, || status(&health("/_cluster/health/kept")) == "red"),
        "index never red: {}\n{}",
        health("/_cluster/health/kept"),
        f.all_stats()
    );
    assert_eq!(status(&health("/_cluster/health")), "red");
    // A write is refused with 503, never taken.
    let mut last = String::new();
    assert!(
        until(60, || {
            let put = support::request(addr, "PUT", "/kept/_doc/9", Some(br#"{"n":9}"#));
            assert!(!(200..300).contains(&put.status), "written with no copy");
            last = format!("{} {}", put.status, put.text());
            put.status == 503
        }),
        "never a 503: {last}"
    );

    // A holder back over its disk keeps the copy: no longer red.
    f.restart(holder);
    assert!(
        until(120, || status(&health("/_cluster/health/kept")) != "red"),
        "still red: {}\n{}",
        health("/_cluster/health/kept"),
        f.all_stats()
    );
}
