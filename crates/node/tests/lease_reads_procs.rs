//! docs/specs/zone-loss-takeover/SPEC.md: where each node's reads of
//! the members registers go, with the lease heartbeat off and on. Twelve
//! node processes in three zones over the S3 emulator with latency, 60 s
//! leases, under load; fleets started in one mode keep it. Each node's
//! reads by reason (`serverless_cost.lease_reads`) and the store's reads of
//! each members key are printed a minute (provisional: one sandbox).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

mod load_rig;
#[path = "proc_rig/fleet.rs"]
mod proc_fleet;
mod proc_rig;
mod suite_rig;

use std::collections::BTreeMap;
use std::time::Duration;

use load_rig::{report, with_load};
use proc_fleet::{FLEET, REASONS, TTL_MS, boot_fleet, lease_reads};
use suite_rig::Cluster;

/// How long each fleet is counted.
const TURN: Duration = Duration::from_secs(180);

/// The fleets, `true` with the heartbeat on.
const FLEETS: [bool; 4] = [false, true, true, false];

/// The store's reads of each key under `cluster/members/`.
fn members_keys(cluster: &Cluster) -> BTreeMap<String, u64> {
    let mut keys = BTreeMap::new();
    for (_, key, n) in cluster.reads_by_key() {
        if key.starts_with("cluster/members/") {
            *keys.entry(key).or_insert(0) += n;
        }
    }
    keys
}

/// One fleet started with the heartbeat `on` or off, counted for [`TURN`]
/// under load: each node's reads by reason, and the store's by key, a
/// minute.
fn one_fleet(fleet: usize, on: bool) {
    let (cluster, ids, nodes) = boot_fleet(on, false);
    let caller = |i: usize| {
        let node = &nodes[i % FLEET];
        move |m: &str, t: &str, b: Option<&str>| node.call(m, t, b)
    };
    let writers: Vec<_> = (0..4).map(|w| caller(w * 3 + 1)).collect();
    let searchers: Vec<_> = (0..2).map(|s| caller(s * 5 + 2)).collect();
    let (mut t, before, after, keys) = with_load(&writers, &searchers, |load| {
        std::thread::sleep(Duration::from_millis(TTL_MS / 3) + Duration::from_secs(5));
        let before: Vec<[u64; 13]> = nodes.iter().map(lease_reads).collect();
        let keys = members_keys(&cluster);
        let t = load.count(TURN);
        let after: Vec<[u64; 13]> = nodes.iter().map(lease_reads).collect();
        let now = members_keys(&cluster);
        let keys: BTreeMap<String, u64> = now
            .into_iter()
            .map(|(k, n)| {
                let was = keys.get(&k).copied().unwrap_or(0);
                (k, n - was)
            })
            .collect();
        (t, before, after, keys)
    });
    report(&format!("fleet {fleet} on={on}"), &mut t);
    let minutes = t.counted.as_secs_f64() / 60.0;
    let per = |n: u64| n as f64 / minutes;
    let mut total = [0_u64; 13];
    println!("  reasons {REASONS:?}");
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        let spent: Vec<u64> = (0..REASONS.len()).map(|k| a[k] - b[k]).collect();
        for (k, n) in spent.iter().enumerate() {
            total[k] += n;
        }
        let shown: Vec<String> = spent.iter().map(|n| format!("{:.1}", per(*n))).collect();
        println!("  {} a minute: [{}]", ids[i], shown.join(", "));
    }
    let shown: Vec<String> = total.iter().map(|n| format!("{:.1}", per(*n))).collect();
    println!(
        "  fleet {fleet} on={on} counted a minute: [{}]",
        shown.join(", ")
    );
    let counted: u64 = total.iter().sum();
    let served: u64 = keys.values().sum();
    println!(
        "  fleet {fleet} on={on} store served {:.1} members reads a minute, nodes counted {:.1} \
         (the rest: swaps' own reads and roles' direct lease reads)",
        per(served),
        per(counted)
    );
    for (key, n) in &keys {
        println!("    {key}: {:.1}", per(*n));
    }
    t.assert_answered();
}

#[test]
#[ignore = "a measurement: about twenty minutes; run with --ignored --nocapture"]
fn measure_lease_reads_by_reason_with_the_heartbeat_off_and_on() {
    for (fleet, on) in FLEETS.into_iter().enumerate() {
        one_fleet(fleet, on);
    }
}

/// Each lease's renewal phase in a fleet started with the heartbeat `on`
/// or off, idle: the stored expiry less the lease time, modulo the renewal
/// period, read from the store every second for a minute.
fn renewal_phases(on: bool) {
    let (cluster, ids, _nodes) = boot_fleet(on, false);
    std::thread::sleep(Duration::from_secs(30));
    let period = (TTL_MS / 3) as i64;
    let mut seen: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for _ in 0..60 {
        for id in &ids {
            let text = cluster
                .register_text(&format!("cluster/members/lease-{id}"))
                .expect("a lease");
            let expires = proc_fleet::number(&text, "expires_at_millis").expect("an expiry") as i64;
            let renewed = expires - TTL_MS as i64;
            let phases = seen.entry(id.clone()).or_default();
            if !phases.contains(&renewed) {
                phases.push(renewed);
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    for (id, renewals) in &seen {
        let phases: Vec<i64> = renewals.iter().map(|r| r.rem_euclid(period)).collect();
        let gaps: Vec<i64> = renewals.windows(2).map(|w| w[1] - w[0]).collect();
        println!("  on={on} {id}: phase mod {period} {phases:?}, gaps {gaps:?}");
    }
}

#[test]
#[ignore = "a measurement: about four minutes; run with --ignored --nocapture"]
fn print_renewal_phases_with_the_heartbeat_off_and_on() {
    renewal_phases(false);
    renewal_phases(true);
}
