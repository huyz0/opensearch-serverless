//! docs/specs/zone-loss-takeover/SPEC.md: a store outage under load with
//! the lease heartbeat off and on. Twelve node processes in three zones
//! over the S3 emulator with latency, 60 s leases, under load; the store
//! answers every request unavailable for a while, then comes back. Printed
//! (provisional: one sandbox): the bulks that failed, when a probe's writes
//! stopped and came back, each node's heartbeat steps, and whether any
//! lease ended revoked.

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

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use load_rig::{report, with_load};
use proc_fleet::{FLEET, STEPS, TTL_MS, boot_fleet, heartbeat_counts};

/// How long before the outage the load is counted.
const BEFORE: Duration = Duration::from_secs(30);

/// How long after the outage the load is counted.
const AFTER: Duration = Duration::from_secs(120);

/// One fleet with the heartbeat `on` or off and the store down for `down`.
fn one_outage(on: bool, down: Duration) {
    let (cluster, ids, nodes) = boot_fleet(on, false);
    let caller = |i: usize| {
        let node = &nodes[i % FLEET];
        move |m: &str, t: &str, b: Option<&str>| node.call(m, t, b)
    };
    let writers: Vec<_> = (0..4).map(|w| caller(w * 3 + 1)).collect();
    let searchers: Vec<_> = (0..2).map(|s| caller(s * 5 + 2)).collect();
    let probe = &nodes[7];
    let (mut t, before, after, seen, (went, back)) = with_load(&writers, &searchers, |load| {
        std::thread::sleep(Duration::from_millis(TTL_MS / 3) + Duration::from_secs(5));
        let before: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            // One document a half second through the probe node: when each
            // write was sent and whether it was acknowledged.
            let probing = scope.spawn(|| {
                let mut seen = Vec::new();
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let sent = Instant::now();
                    let r = probe.call("PUT", &format!("/load/_doc/p{n}"), Some(r#"{"n":1}"#));
                    seen.push((sent, (200..300).contains(&r.status)));
                    n += 1;
                    std::thread::sleep(Duration::from_millis(500));
                }
                seen
            });
            let outage = scope.spawn(|| {
                std::thread::sleep(BEFORE);
                let went = Instant::now();
                cluster.set_store_down(true);
                std::thread::sleep(down);
                cluster.set_store_down(false);
                (went, Instant::now())
            });
            let t = load.count(BEFORE + down + AFTER);
            stop.store(true, Ordering::Relaxed);
            let after: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
            let times = outage.join().expect("outage");
            (t, before, after, probing.join().expect("probe"), times)
        })
    });
    report(&format!("outage {down:?} on={on}"), &mut t);
    println!("  failed bulks {}", t.failed.len());
    for f in t.failed.iter().take(3) {
        println!("    {}", &f[..f.len().min(200)]);
    }
    // Seconds from the store going down, negative before it.
    let since = |at: Instant| {
        if at >= went {
            at.duration_since(went).as_secs_f64()
        } else {
            -went.duration_since(at).as_secs_f64()
        }
    };
    let last_ok_before = seen
        .iter()
        .filter(|(at, ok)| *ok && *at < went)
        .map(|(at, _)| *at)
        .max();
    let first_failed = seen
        .iter()
        .find(|(at, ok)| !*ok && *at >= went - Duration::from_secs(1))
        .map(|(at, _)| *at);
    let first_ok_after = seen
        .iter()
        .find(|(at, ok)| *ok && *at >= back)
        .map(|(at, _)| *at);
    let failed_after = seen.iter().filter(|(at, ok)| !*ok && *at >= back).count();
    println!(
        "  probe: last ack before {:?} s, first refusal {:?} s, store back {:.1} s, first ack after {:?} s, refusals after the store came back {failed_after}",
        last_ok_before.map(since),
        first_failed.map(since),
        since(back),
        first_ok_after.map(since),
    );
    let mut total = [0_u64; 5];
    for (i, (b, a)) in before.iter().zip(&after).enumerate() {
        let spent: Vec<u64> = (0..STEPS.len()).map(|k| a[k] - b[k]).collect();
        for (k, n) in spent.iter().enumerate() {
            total[k] += n;
        }
        if spent.iter().any(|n| *n > 0) {
            println!("  {}: {STEPS:?} {spent:?}", ids[i]);
        }
    }
    println!("  heartbeat over the run: {STEPS:?} {total:?}");
    let revoked: Vec<&String> = ids
        .iter()
        .filter(|id| {
            cluster
                .register_text(&format!("cluster/members/lease-{id}"))
                .is_some_and(|l| l.contains("\"revoked\":true"))
        })
        .collect();
    println!("  leases revoked at the end: {revoked:?}");
}

#[test]
#[ignore = "a measurement: about twenty-five minutes; run with --ignored --nocapture"]
fn measure_a_store_outage_with_the_heartbeat_off_and_on() {
    for down in [20, 35] {
        for on in [false, true] {
            one_outage(on, Duration::from_secs(down));
        }
    }
}
