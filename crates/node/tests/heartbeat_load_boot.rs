//! docs/specs/zone-loss-takeover/SPEC.md: a loaded fleet with the
//! lease heartbeat off and on. Twelve nodes in three zones in one process
//! over the S3 emulator with latency, 60 s leases. Writers and searchers run
//! without a pause; the heartbeat is switched off and on (`verdict` with the
//! zone verdict) through the cluster settings in turns ordered against
//! drift, and each turn is counted once the switch has reached every lease.
//! Each mode's write and search latency and the object-store requests of
//! the turn (all of them, and those under `cluster/members/`, where leases,
//! the members index and verdict slots live) are printed (provisional: one
//! sandbox, every node in one process). Every write and search is answered
//! and no verdict is taken.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

mod suite_rig;

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use oss_blob::S3Op;
use suite_rig::{Cluster, wait_for};

const FLEET: usize = 12;

const TTL_MS: u64 = 60_000;

/// How long each turn is counted.
const TURN: Duration = Duration::from_secs(40);

/// The turns, `true` with the heartbeat on: off-on-on-off-on-off-off-on,
/// so a drift that grows with time (the index grows) falls alike on both
/// modes.
const TURNS: [bool; 8] = [false, true, true, false, true, false, false, true];

/// Fleets, each started afresh.
const ROUNDS: usize = 3;

const WRITERS: usize = 4;
const SEARCHERS: usize = 2;

/// Sets its flag when dropped, on a panic too.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

const OPS: [S3Op; 7] = [
    S3Op::Get,
    S3Op::GetRange,
    S3Op::Head,
    S3Op::Put,
    S3Op::Copy,
    S3Op::List,
    S3Op::Delete,
];

/// What one mode's turns took: latencies, requests not answered with a
/// success, and object-store requests.
#[derive(Default)]
struct Taken {
    writes: Vec<Duration>,
    searches: Vec<Duration>,
    failed: Vec<String>,
    requests: u64,
    members_requests: u64,
    counted: Duration,
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let at = (sorted.len() * p / 100).min(sorted.len().saturating_sub(1));
    sorted.get(at).copied().unwrap_or_default()
}

fn under(cluster: &Cluster, prefix: &str) -> u64 {
    OPS.iter().map(|op| cluster.sent_under(*op, prefix)).sum()
}

fn report(mode: &str, t: &mut Taken) {
    t.writes.sort();
    t.searches.sort();
    let minutes = t.counted.as_secs_f64() / 60.0;
    println!(
        "{mode}: {} bulk writes p50 {:?} p99 {:?}; {} searches p50 {:?} p99 {:?}; \
         {:.0} requests a minute, {:.1} under cluster/members/",
        t.writes.len(),
        percentile(&t.writes, 50),
        percentile(&t.writes, 99),
        t.searches.len(),
        percentile(&t.searches, 50),
        percentile(&t.searches, 99),
        t.requests as f64 / minutes,
        t.members_requests as f64 / minutes,
    );
}

/// Puts the heartbeat `on` (`verdict` with the zone verdict) or off.
fn switch(cluster: &Cluster, on: bool) {
    cluster.put_setting(
        "serverless.lease.heartbeat",
        if on { "verdict" } else { "off" },
    );
    cluster.put_setting(
        "serverless.lease.heartbeat.zone_verdict",
        if on { "true" } else { "false" },
    );
}

/// One fleet through every turn, or, with `steady`, a fleet started in that
/// mode through two turns of it: what each mode took, `[off, on]`.
fn one_round(round: usize, steady: Option<bool>) -> [Taken; 2] {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    if let Some(on) = steady {
        switch(&cluster, on);
    }
    let mut slots = Vec::new();
    for i in 0..FLEET {
        cluster.set("OSS_NODE_ATTR_ZONE", ["a", "b", "c"][i % 3]);
        slots.push(cluster.add(&format!("n{i}")));
    }
    let ids: Vec<String> = (0..FLEET).map(|i| format!("n{i}")).collect();
    wait_for("every node sees the fleet", 90, || {
        slots.iter().all(|&s| cluster.nodes_seen(s) == FLEET as u64)
    });
    let made = cluster.call(
        slots[0],
        "PUT",
        "/load",
        Some(r#"{"settings":{"index":{"number_of_shards":6}},"mappings":{"properties":{"n":{"type":"integer"},"t":{"type":"text"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());

    let taken = Mutex::new(Taken::default());
    let (counting, stop) = (AtomicBool::new(false), AtomicBool::new(false));
    let next = AtomicUsize::new(0);
    let mut by_mode = [Taken::default(), Taken::default()];
    let cluster = &cluster;
    std::thread::scope(|scope| {
        // Stops the writers and searchers when the turns end or a wait
        // panics, so the scope's join never waits on them forever.
        let _stop = StopOnDrop(&stop);
        for w in 0..WRITERS {
            let (taken, counting, stop, next) = (&taken, &counting, &stop, &next);
            let slot = slots[(w * 3 + 1) % FLEET];
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut body = String::new();
                    for _ in 0..10 {
                        let n = next.fetch_add(1, Ordering::Relaxed);
                        body.push_str(&format!(
                            "{{\"index\":{{\"_index\":\"load\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n},\"t\":\"word{} other\"}}\n",
                            n % 97
                        ));
                    }
                    let started = Instant::now();
                    let r = cluster.call(slot, "POST", "/_bulk", Some(&body));
                    let took = started.elapsed();
                    if counting.load(Ordering::Relaxed) {
                        let mut t = taken.lock().unwrap();
                        if r.status == 200 && r.text().contains("\"errors\":false") {
                            t.writes.push(took);
                        } else {
                            t.failed.push(format!("bulk {}: {}", r.status, r.text()));
                        }
                    }
                }
            });
        }
        for s in 0..SEARCHERS {
            let (taken, counting, stop) = (&taken, &counting, &stop);
            let slot = slots[(s * 5 + 2) % FLEET];
            scope.spawn(move || {
                let query = r#"{"query":{"match":{"t":"word7"}},"size":10}"#;
                while !stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let r = cluster.call(slot, "POST", "/load/_search", Some(query));
                    let took = started.elapsed();
                    if counting.load(Ordering::Relaxed) {
                        let mut t = taken.lock().unwrap();
                        if r.status == 200 {
                            t.searches.push(took);
                        } else {
                            t.failed.push(format!("search {}: {}", r.status, r.text()));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
        }
        let turns: &[bool] = match steady {
            Some(true) => &[true, true],
            Some(false) => &[false, false],
            None => &TURNS,
        };
        for (turn, &on) in turns.iter().enumerate() {
            switch(cluster, on);
            // Every lease says the switch (a node adds or drops the role at
            // its next renewal), then a refresh and two ping rounds.
            wait_for("every lease shows the switch", 90, || {
                ids.iter().all(|id| {
                    cluster
                        .register_text(&format!("cluster/members/lease-{id}"))
                        .is_some_and(|l| l.contains("\"heartbeat\"") == on)
                })
            });
            std::thread::sleep(Duration::from_millis(TTL_MS / 3) + Duration::from_secs(5));
            let (all, members, started) = (
                under(cluster, ""),
                under(cluster, "cluster/members/"),
                Instant::now(),
            );
            counting.store(true, Ordering::Relaxed);
            std::thread::sleep(TURN);
            counting.store(false, Ordering::Relaxed);
            let mut t = std::mem::take(&mut *taken.lock().unwrap());
            t.counted = started.elapsed();
            t.requests = under(cluster, "") - all;
            t.members_requests = under(cluster, "cluster/members/") - members;
            report(&format!("round {round} turn {turn} on={on}"), &mut t);
            let into = &mut by_mode[usize::from(on)];
            into.writes.extend(t.writes);
            into.searches.extend(t.searches);
            into.failed.extend(t.failed);
            into.requests += t.requests;
            into.members_requests += t.members_requests;
            into.counted += t.counted;
        }
    });
    assert!(
        cluster
            .register_text("cluster/members/members-verdicts")
            .is_none_or(|v| !v.contains('#')),
        "no verdict is taken in a healthy fleet"
    );
    by_mode
}

#[test]
#[ignore = "a measurement: about forty minutes; run with --ignored --nocapture"]
fn measure_write_and_search_latency_with_the_heartbeat_off_and_on() {
    for round in 0..ROUNDS {
        let [mut off, mut on] = one_round(round, None);
        report(&format!("round {round} off"), &mut off);
        report(&format!("round {round} verdict + zone verdict"), &mut on);
        for t in [&off, &on] {
            assert!(
                t.failed.is_empty(),
                "{:?}",
                &t.failed[..t.failed.len().min(3)]
            );
            assert!(!t.writes.is_empty() && !t.searches.is_empty());
        }
    }
}

/// Fleets that start with the heartbeat off or on and keep it, off-on-on-off,
/// so a cost of switching is told from a cost of running with it on.
#[test]
#[ignore = "a measurement: about fifteen minutes; run with --ignored --nocapture"]
fn measure_steady_fleets_with_the_heartbeat_off_and_on() {
    for (round, on) in [false, true, true, false].into_iter().enumerate() {
        let mut taken = one_round(round, Some(on));
        let t = &mut taken[usize::from(on)];
        report(&format!("steady fleet {round} on={on}"), t);
        assert!(
            t.failed.is_empty(),
            "{:?}",
            &t.failed[..t.failed.len().min(3)]
        );
        assert!(!t.writes.is_empty() && !t.searches.is_empty());
    }
}
