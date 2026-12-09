//! docs/specs/write-hold-during-takeover: what a client sees when the node
//! that owns shards is killed, with the hold off and on. Three real nodes on
//! one store behind an S3 front end with request latency, through REST only.
//!
//! Outside the default run for the cost of three nodes and about a minute:
//! `cargo test -p oss-node --features reader,writer,coordinator --test
//! write_hold_fault -- --ignored --nocapture`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

mod suite_rig;

use std::time::{Duration, Instant};

use suite_rig::{Cluster, wait_for};

const TTL_MS: u64 = 3_000;
const SHARDS: u32 = 6;
/// How long the client writes after the kill.
const WATCH: Duration = Duration::from_secs(30);

/// What one client saw after the kill.
#[derive(Debug)]
struct Seen {
    attempts: u32,
    failed: u32,
    /// How long after the kill the last failed write ended.
    last_failure: Duration,
    /// The slowest answer.
    slowest: Duration,
    /// The store requests the whole cluster made while the client watched.
    requests: u64,
}

fn cluster() -> Option<Cluster> {
    let mut cluster = Cluster::new(TTL_MS, 4, false)?;
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    wait_for("every node sees three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    Some(cluster)
}

fn one_doc(index: &str, id: u32) -> String {
    format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id}}}\n")
}

/// Kills the node that owns the most shards, with `hold` set when given, and
/// writes one document at a time through a survivor for [`WATCH`].
fn run(mut cluster: Cluster, hold: Option<&str>) -> Seen {
    let body = format!("{{\"settings\":{{\"index\":{{\"number_of_shards\":{SHARDS}}}}}}}");
    let made = cluster.call(0, "PUT", "/logs", Some(&body));
    assert_eq!(made.status, 200, "{}", made.text());
    // Every shard has an owner before the kill.
    for id in 0..60u32 {
        let r = cluster.call(1, "POST", "/_bulk?refresh=true", Some(&one_doc("logs", id)));
        assert_eq!(r.status, 200, "{}", r.text());
    }
    if let Some(hold) = hold {
        cluster.put_setting("serverless.write.hold_millis", hold);
        // The settings poll.
        std::thread::sleep(Duration::from_secs(12));
    }
    cluster.kill(0);
    let killed = Instant::now();
    let mut seen = Seen {
        attempts: 0,
        failed: 0,
        last_failure: Duration::ZERO,
        slowest: Duration::ZERO,
        requests: 0,
    };
    let before = cluster.sent_total().0;
    let mut id = 1_000u32;
    while killed.elapsed() < WATCH {
        let started = Instant::now();
        let r = cluster.call(1, "POST", "/_bulk", Some(&one_doc("logs", id)));
        seen.slowest = seen.slowest.max(started.elapsed());
        seen.attempts = seen.attempts.saturating_add(1);
        if r.status != 200 || r.text().contains("\"errors\":true") {
            seen.failed = seen.failed.saturating_add(1);
            seen.last_failure = killed.elapsed();
        }
        id = id.saturating_add(1);
        std::thread::sleep(Duration::from_millis(50));
    }
    seen.requests = cluster.sent_total().0.saturating_sub(before);
    seen
}

#[test]
#[ignore = "three nodes and a minute; run by hand"]
fn a_killed_owner_with_the_hold_off_and_on() {
    let Some(off_cluster) = cluster() else { return };
    let off = run(off_cluster, None);
    eprintln!("hold off: {off:?}");
    let on = run(cluster().expect("cluster"), Some("30000"));
    eprintln!("hold 30 s: {on:?}");
    assert!(on.failed <= off.failed, "the hold must not add errors");
    // A held group is placed again from memory: the run costs what a run without the hold does,
    // within the noise of its background renewals.
    assert!(
        on.requests
            <= off
                .requests
                .saturating_add(off.requests / 10)
                .saturating_add(20),
        "the hold added store requests: {} against {}",
        on.requests,
        off.requests
    );
}
