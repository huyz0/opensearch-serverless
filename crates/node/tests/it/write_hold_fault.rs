//! docs/specs/write-hold-during-takeover: what a client sees when the node
//! that owns shards is killed, with the hold off and on. Three real nodes on
//! one store behind an S3 front end with request latency, through REST only.
//!
//! Outside the default run for the cost of three nodes and about a minute:
//! `cargo test -p oss-node --features reader,writer,coordinator --test it
//! write_hold_fault:: -- --ignored --nocapture`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use std::time::{Duration, Instant};

use suite_rig::{Cluster, wait_for};

/// The lease time: 3 s by default, `WRITE_HOLD_TTL_MS` for a production-timing run.
fn ttl_ms() -> u64 {
    std::env::var("WRITE_HOLD_TTL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3_000)
}

/// The hold window of the "on" runs: 30 s by default, `WRITE_HOLD_MILLIS` to change it.
fn hold_millis() -> String {
    std::env::var("WRITE_HOLD_MILLIS").unwrap_or_else(|_| "30000".to_owned())
}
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
    let mut cluster = Cluster::new(ttl_ms(), 4, false)?;
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    wait_for("every node sees three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(ttl_ms()));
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
    let on = run(cluster().expect("cluster"), Some(hold_millis().as_str()));
    eprintln!("hold {} ms: {on:?}", hold_millis());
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

/// What the clients writing to shards that never lost their owner saw.
#[derive(Debug)]
struct Calm {
    attempts: u32,
    failed: u32,
    slowest: Duration,
    /// The 99th-percentile answer time.
    p99: Duration,
}

/// Kills the node that owns the most shards of `logs`, then runs a client on
/// `logs` (its writes are held when `hold` is set) beside `CALM_CLIENTS`
/// clients writing to single-shard indices a survivor owns.
fn run_busy(mut cluster: Cluster, hold: Option<&str>) -> Calm {
    let body = format!("{{\"settings\":{{\"index\":{{\"number_of_shards\":{SHARDS}}}}}}}");
    assert_eq!(cluster.call(0, "PUT", "/logs", Some(&body)).status, 200);
    let one = "{\"settings\":{\"index\":{\"number_of_shards\":1}}}";
    let names: Vec<String> = (0..12).map(|n| format!("calm{n}")).collect();
    for name in &names {
        assert_eq!(
            cluster
                .call(0, "PUT", &format!("/{name}"), Some(one))
                .status,
            200
        );
    }
    for id in 0..3u32 {
        for index in std::iter::once("logs").chain(names.iter().map(String::as_str)) {
            let r = cluster.call(1, "POST", "/_bulk?refresh=true", Some(&one_doc(index, id)));
            assert_eq!(r.status, 200, "{}", r.text());
        }
    }
    let calm: Vec<&String> = names
        .iter()
        .filter(|n| cluster.owner_slot(n, 0).is_some_and(|slot| slot != 0))
        .collect();
    assert!(calm.len() >= CALM_CLIENTS, "too few survivor-owned indices");
    if let Some(hold) = hold {
        cluster.put_setting("serverless.write.hold_millis", hold);
        std::thread::sleep(Duration::from_secs(12));
    }
    cluster.kill(0);
    let killed = Instant::now();
    let cluster = &cluster;
    let mut times: Vec<Duration> = Vec::new();
    let mut failed = 0u32;
    std::thread::scope(|scope| {
        let clients: Vec<_> = calm
            .iter()
            .take(CALM_CLIENTS)
            .enumerate()
            .map(|(n, index)| {
                scope.spawn(move || {
                    let mut seen = Vec::new();
                    let mut bad = 0u32;
                    let mut id = 10_000u32;
                    while killed.elapsed() < WATCH {
                        let started = Instant::now();
                        let slot = usize::from(n % 2 == 0).saturating_add(1);
                        let r = cluster.call(slot, "POST", "/_bulk", Some(&one_doc(index, id)));
                        seen.push(started.elapsed());
                        if r.status != 200 || r.text().contains("\"errors\":true") {
                            bad = bad.saturating_add(1);
                        }
                        id = id.saturating_add(1);
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    (seen, bad)
                })
            })
            .collect();
        // Writes to the dead owner's shards, held when the hold is on.
        let mut id = 1_000u32;
        while killed.elapsed() < WATCH {
            let _ = cluster.call(1, "POST", "/_bulk", Some(&one_doc("logs", id)));
            id = id.saturating_add(1);
            std::thread::sleep(Duration::from_millis(50));
        }
        for client in clients {
            let (seen, bad) = client.join().expect("a client ran");
            times.extend(seen);
            failed = failed.saturating_add(bad);
        }
    });
    times.sort();
    let at = times
        .len()
        .saturating_sub(1)
        .saturating_sub(times.len() / 100);
    Calm {
        attempts: u32::try_from(times.len()).unwrap_or(u32::MAX),
        failed,
        slowest: times.last().copied().unwrap_or_default(),
        p99: times.get(at).copied().unwrap_or_default(),
    }
}

/// Clients writing to shards whose owner is alive.
const CALM_CLIENTS: usize = 4;

#[test]
#[ignore = "three nodes and a minute and a half; run by hand"]
fn writes_to_healthy_shards_are_not_slowed_by_a_held_dead_owner() {
    let Some(off_cluster) = cluster() else { return };
    let off = run_busy(off_cluster, None);
    eprintln!("hold off: {off:?}");
    let on = run_busy(cluster().expect("cluster"), Some(hold_millis().as_str()));
    eprintln!("hold {} ms: {on:?}", hold_millis());
    assert!(
        on.attempts > 100 && off.attempts > 100,
        "the clients barely wrote"
    );
    eprintln!("slowest: off {:?}, on {:?}", off.slowest, on.slowest);
    assert!(
        on.failed <= off.failed,
        "the hold must not fail healthy writes"
    );
    assert!(
        on.p99
            <= off
                .p99
                .saturating_mul(2)
                .saturating_add(Duration::from_millis(250)),
        "the hold slowed healthy writes: {:?} against {:?}",
        on.p99,
        off.p99
    );
}
