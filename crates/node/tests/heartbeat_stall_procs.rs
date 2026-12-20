//! docs/specs/zone-loss-takeover/SPEC.md (Z23): a loaded fleet of twelve
//! node processes with the lease heartbeat off and on, in which one node is
//! starved (stopped for most of every few seconds, as a saturated host
//! answers late) or lost (stopped for good). Each run prints the fleet's
//! write and search latency, what failed, each step of the heartbeat
//! judgements, whether and when the node's lease was revoked or ran out,
//! and the verdicts taken (provisional: one sandbox).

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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use load_rig::{report, with_load};
use proc_fleet::{FLEET, STEPS, boot_fleet, heartbeat_counts};
use suite_rig::Cluster;

const WRITERS: usize = 4;
const SEARCHERS: usize = 2;

/// The node starved or lost: no client calls it directly.
const VICTIM: usize = 5;

/// How long a starved node's turn is counted.
const STARVED_TURN: Duration = Duration::from_secs(300);

/// How long a lost node's turn is counted, from the stop.
const LOST_TURN: Duration = Duration::from_secs(150);

/// What became of the victim's lease, seconds after the watch began.
#[derive(Debug, Default)]
struct Fate {
    revoked_after: Option<f64>,
    expired_after: Option<f64>,
}

/// Watches the victim's lease every half second until `done`.
fn watch(cluster: &Cluster, id: &str, done: &AtomicBool) -> Fate {
    let (start, mut fate) = (Instant::now(), Fate::default());
    let key = format!("cluster/members/lease-{id}");
    while !done.load(Ordering::Relaxed) {
        let text = cluster.register_text(&key).unwrap_or_default();
        let at = start.elapsed().as_secs_f64();
        if fate.revoked_after.is_none() && text.contains("\"revoked\":true") {
            fate.revoked_after = Some(at);
        }
        let expires = text
            .split_once("\"expires_at_millis\":")
            .and_then(|(_, r)| r.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|n| n.parse::<u128>().ok());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after the epoch")
            .as_millis();
        if fate.expired_after.is_none() && expires.is_some_and(|e| e < now) {
            fate.expired_after = Some(at);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    fate
}

/// One fleet with the heartbeat `on` or off whose victim is stopped for
/// `stopped` of every `stopped + running` (for good when `running` is
/// zero) while the fleet is counted for `turn`.
fn run(on: bool, (stopped, running): (Duration, Duration), turn: Duration) {
    let (cluster, ids, nodes) = boot_fleet(on, false);
    let caller = |i: usize| {
        let node = &nodes[i % FLEET];
        move |m: &str, t: &str, b: Option<&str>| node.call(m, t, b)
    };
    let writers: Vec<_> = (0..WRITERS).map(|w| caller(w * 3 + 1)).collect();
    let searchers: Vec<_> = (0..SEARCHERS).map(|s| caller(s * 5 + 2)).collect();
    let name = if running.is_zero() {
        format!("lost on={on}")
    } else {
        format!("starved {stopped:?}/{running:?} on={on}")
    };
    with_load(&writers, &searchers, |load| {
        std::thread::sleep(Duration::from_millis(proc_fleet::TTL_MS / 3) + Duration::from_secs(5));
        let others: Vec<usize> = (0..FLEET).filter(|i| *i != VICTIM).collect();
        let before: Vec<[u64; 5]> = others
            .iter()
            .map(|i| heartbeat_counts(&nodes[*i]))
            .collect();
        let done = Arc::new(AtomicBool::new(false));
        let victim = &nodes[VICTIM];
        let (mut t, fate) = std::thread::scope(|s| {
            let watching = s.spawn(|| watch(&cluster, &ids[VICTIM], &done));
            let starving = s.spawn(|| {
                victim.signal("STOP");
                while !running.is_zero() && !done.load(Ordering::Relaxed) {
                    std::thread::sleep(stopped);
                    victim.signal("CONT");
                    std::thread::sleep(running);
                    victim.signal("STOP");
                }
            });
            let t = load.count(turn);
            done.store(true, Ordering::Relaxed);
            starving.join().expect("the starving thread");
            victim.signal("CONT");
            (t, watching.join().expect("the watch"))
        });
        let after: Vec<[u64; 5]> = others
            .iter()
            .map(|i| heartbeat_counts(&nodes[*i]))
            .collect();
        report(&name, &mut t);
        let spent: Vec<u64> = (0..STEPS.len())
            .map(|k| after.iter().zip(&before).map(|(a, b)| a[k] - b[k]).sum())
            .collect();
        let worst = t.writes.last().copied().unwrap_or_default();
        println!("  others' heartbeat: {STEPS:?} {spent:?}");
        println!("  victim's lease: {fate:?}; slowest write {worst:?}");
        println!("  {} failed; first: {:?}", t.failed.len(), t.failed.first());
        let slots = cluster.register_text("cluster/members/members-verdicts");
        println!("  verdict register: {slots:?}");
    });
}

#[test]
#[ignore = "a measurement: about thirty minutes; run with --ignored --nocapture"]
fn measure_a_starved_node_under_load_with_the_heartbeat_off_and_on() {
    for (stopped, running) in [(2, 1), (4, 1)] {
        for on in [false, true] {
            let cycle = (Duration::from_secs(stopped), Duration::from_secs(running));
            run(on, cycle, STARVED_TURN);
        }
    }
}

#[test]
#[ignore = "a measurement: about fifteen minutes; run with --ignored --nocapture"]
fn measure_a_node_lost_under_load_with_the_heartbeat_off_and_on() {
    for on in [false, true] {
        run(on, (Duration::ZERO, Duration::ZERO), LOST_TURN);
    }
}
