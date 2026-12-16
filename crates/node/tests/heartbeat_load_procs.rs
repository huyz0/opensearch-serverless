//! docs/specs/zone-loss-takeover/SPEC.md: a loaded fleet with the lease
//! heartbeat off and on, each node a process of its own. Twelve node
//! processes in three zones over the S3 emulator with latency, 60 s leases;
//! fleets started in one mode keep it, off and on in turn. Each fleet's write
//! and search latency, its object-store reads (all, and those under
//! `cluster/members/`, by key, and every key by shape) and each node's
//! heartbeat counts (suspects, the
//! judgements made from the held lease, stored leases read, verdicts) are
//! printed (provisional: one sandbox). Every write and search is answered,
//! no verdict is taken and no node counts one.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

mod load_rig;
mod proc_rig;
mod suite_rig;

use std::time::Duration;

use load_rig::{INDEX, Taken, percentile, report, with_load};
use oss_blob::S3Op;
use proc_rig::{Proc, spawn};
use suite_rig::{Cluster, wait_for};

const FLEET: usize = 12;

const TTL_MS: u64 = 60_000;

/// How long each fleet is counted.
const TURN: Duration = Duration::from_secs(60);

/// The fleets, `true` with the heartbeat on, ordered so neither mode always
/// runs first.
const FLEETS: [bool; 6] = [false, true, true, false, false, true];

const WRITERS: usize = 4;
const SEARCHERS: usize = 2;

/// The heartbeat counts each node shows, in the order printed.
const STEPS: [&str; 5] = [
    "suspects",
    "held_fresh",
    "store_checks",
    "not_missed",
    "verdicts",
];

const OPS: [S3Op; 7] = [
    S3Op::Get,
    S3Op::GetRange,
    S3Op::Head,
    S3Op::Put,
    S3Op::Copy,
    S3Op::List,
    S3Op::Delete,
];

fn under(cluster: &Cluster, prefix: &str) -> u64 {
    OPS.iter().map(|op| cluster.sent_under(*op, prefix)).sum()
}

/// A key as the breakdown counts it: keys under `cluster/members/` (each
/// lease, the members index, digest and verdict register) as they are,
/// any other key by its shape, digits standing for ids, numbers and
/// generations.
fn shape(key: &str) -> String {
    if key.starts_with("cluster/members/") {
        return key.to_owned();
    }
    let mut out = String::new();
    for c in key.chars() {
        if c.is_ascii_digit() {
            if !out.ends_with('#') {
                out.push('#');
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Reads by kind and [`shape`] (the emulator counts only reads by key).
fn by_shape(cluster: &Cluster) -> std::collections::BTreeMap<(String, String), u64> {
    let mut shapes = std::collections::BTreeMap::new();
    for (op, key, n) in cluster.reads_by_key() {
        *shapes.entry((format!("{op:?}"), shape(&key))).or_insert(0) += n;
    }
    shapes
}

/// Prints every key under `cluster/members/` and the other key shapes that
/// took the most reads between `before` and `after`, a minute's worth over
/// `minutes`.
fn print_shapes(
    before: &std::collections::BTreeMap<(String, String), u64>,
    after: &std::collections::BTreeMap<(String, String), u64>,
    minutes: f64,
) {
    let mut spent: Vec<(u64, &(String, String))> = after
        .iter()
        .map(|(k, n)| (n - before.get(k).copied().unwrap_or(0), k))
        .filter(|(n, _)| *n > 0)
        .collect();
    spent.sort_by_key(|s| std::cmp::Reverse(s.0));
    let (members, others): (Vec<_>, Vec<_>) = spent
        .iter()
        .partition(|(_, (_, key))| key.starts_with("cluster/members/"));
    for (n, (op, key)) in members.iter().chain(others.iter().take(25)) {
        println!("    {op} {key}: {:.1}", *n as f64 / minutes);
    }
}

fn number(text: &str, field: &str) -> Option<u64> {
    let (_, rest) = text.split_once(&format!("\"{field}\":"))?;
    rest.chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// Each step's count on `node`, in [`STEPS`] order.
fn heartbeat_counts(node: &Proc) -> [u64; 5] {
    let stats = node.call("GET", "/_nodes/_local/stats/serverless_cost", None);
    assert_eq!(stats.status, 200, "{}", stats.text());
    let text = stats.text();
    let (_, heartbeat) = text
        .split_once("\"heartbeat\":")
        .expect("the cost section has heartbeat counts");
    STEPS.map(|step| number(heartbeat, step).expect("a count"))
}

/// One fleet started with the heartbeat `on` or off, counted for `turn`
/// (with the reads by key shape when `shapes`): what it took, its latencies
/// sorted, and each node's heartbeat counts over the turn printed.
fn one_fleet(fleet: usize, on: bool, turn: Duration, shapes: bool) -> Taken {
    one_fleet_with(fleet, (on, false), turn, shapes)
}

/// A fleet of [`FLEET`] node processes in three zones over one emulated
/// store, the heartbeat `on` or off and the peer view as `peer_view`, every
/// node seeing the fleet, the index made and every lease showing the mode.
fn boot_fleet(on: bool, peer_view: bool) -> (Cluster, Vec<String>, Vec<Proc>) {
    let cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    cluster.put_setting("serverless.lease.peer_view", &peer_view.to_string());
    put_mode(&cluster, on);
    let ids: Vec<String> = (0..FLEET).map(|i| format!("p{i}")).collect();
    let nodes: Vec<Proc> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| spawn(&cluster, id, ["a", "b", "c"][i % 3]))
        .collect();
    wait_for("every node sees the fleet", 90, || {
        nodes.iter().all(|n| {
            number(
                &n.call("GET", "/_cluster/health", None).text(),
                "number_of_nodes",
            ) == Some(FLEET as u64)
        })
    });
    let made = nodes[0].call("PUT", "/load", Some(INDEX));
    assert_eq!(made.status, 200, "{}", made.text());
    wait_mode(&cluster, &ids, on);
    (cluster, ids, nodes)
}

/// Turns the heartbeat `verdict` and the zone verdict on, or both off.
fn put_mode(cluster: &Cluster, on: bool) {
    cluster.put_setting(
        "serverless.lease.heartbeat",
        if on { "verdict" } else { "off" },
    );
    cluster.put_setting(
        "serverless.lease.heartbeat.zone_verdict",
        if on { "true" } else { "false" },
    );
}

/// Waits until every lease shows the mode: a node says it answers
/// heartbeats at its first renewal after it reads the mode.
fn wait_mode(cluster: &Cluster, ids: &[String], on: bool) {
    wait_for("every lease shows the mode", 90, || {
        ids.iter().all(|id| {
            cluster
                .register_text(&format!("cluster/members/lease-{id}"))
                .is_some_and(|l| l.contains("\"heartbeat\"") == on)
        })
    });
}

/// [`one_fleet`] with the heartbeat `on` or off and the fleet view taken
/// from peers (`serverless.lease.peer_view`) when `peer_view`.
fn one_fleet_with(
    fleet: usize,
    (on, peer_view): (bool, bool),
    turn: Duration,
    shapes: bool,
) -> Taken {
    let (cluster, ids, nodes) = boot_fleet(on, peer_view);
    let caller = |i: usize| {
        let node = &nodes[i % FLEET];
        move |m: &str, t: &str, b: Option<&str>| node.call(m, t, b)
    };
    let writers: Vec<_> = (0..WRITERS).map(|w| caller(w * 3 + 1)).collect();
    let searchers: Vec<_> = (0..SEARCHERS).map(|s| caller(s * 5 + 2)).collect();
    let (mut t, before, after) = with_load(&writers, &searchers, |load| {
        std::thread::sleep(Duration::from_millis(TTL_MS / 3) + Duration::from_secs(5));
        let before: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
        let (all, members) = (under(&cluster, ""), under(&cluster, "cluster/members/"));
        let seen = shapes.then(|| by_shape(&cluster));
        let mut t = load.count(turn);
        let minutes = t.counted.as_secs_f64() / 60.0;
        if let Some(seen) = seen {
            print_shapes(&seen, &by_shape(&cluster), minutes);
        }
        t.reads = under(&cluster, "") - all;
        t.members_reads = under(&cluster, "cluster/members/") - members;
        let after: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
        (t, before, after)
    });
    report(
        &format!("fleet {fleet} on={on} peer_view={peer_view}"),
        &mut t,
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
    println!("  fleet {fleet} heartbeat over the turn: {STEPS:?} {total:?}");
    t.assert_answered();
    assert_eq!(total, [0; 5], "no node has a suspect in a healthy fleet");
    assert!(
        cluster
            .register_text("cluster/members/members-verdicts")
            .is_none_or(|v| !v.contains('#')),
        "no verdict slot is taken"
    );
    t
}

#[test]
#[ignore = "a measurement: about twenty minutes; run with --ignored --nocapture"]
fn measure_process_fleets_with_the_heartbeat_off_and_on() {
    for (fleet, on) in FLEETS.into_iter().enumerate() {
        one_fleet(fleet, on, TURN, true);
    }
}

/// Fleets a mode in the long measurement.
const LONG_FLEETS: usize = 5;

/// How long each fleet of the long measurement is counted.
const LONG_TURN: Duration = Duration::from_secs(300);

/// `LONG_FLEETS` off and as many on, in an order drawn from `seed`.
fn long_order(seed: u64) -> Vec<bool> {
    order_of(LONG_FLEETS, seed)
}

/// `each` off and as many on, in an order drawn from `seed`.
fn order_of(each: usize, seed: u64) -> Vec<bool> {
    let mut order: Vec<bool> = (0..each * 2).map(|i| i % 2 == 1).collect();
    let mut x = seed | 1;
    for i in (1..order.len()).rev() {
        // xorshift: enough to shuffle a measurement's order.
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        order.swap(i, (x % (i as u64 + 1)) as usize);
    }
    order
}

#[test]
fn the_long_order_has_as_many_fleets_of_each_mode_and_depends_on_the_seed() {
    let order = long_order(7);
    assert_eq!(order.iter().filter(|on| **on).count(), LONG_FLEETS);
    assert_eq!(order.len(), LONG_FLEETS * 2);
    assert_ne!(order, long_order(8));
}

#[test]
#[ignore = "a measurement: about seventy minutes; run with --ignored --nocapture"]
fn measure_long_process_fleets_in_a_random_order() {
    let seed = seed();
    let order = long_order(seed);
    println!("seed {seed}: order {order:?}");
    let mut p99s: [Vec<(Duration, Duration)>; 2] = [Vec::new(), Vec::new()];
    for (fleet, on) in order.into_iter().enumerate() {
        let t = one_fleet(fleet, on, LONG_TURN, false);
        p99s[usize::from(on)].push((percentile(&t.writes, 99), percentile(&t.searches, 99)));
    }
    for (on, seen) in p99s.iter().enumerate() {
        let mean = |f: fn(&(Duration, Duration)) -> Duration| {
            seen.iter().map(f).sum::<Duration>() / seen.len() as u32
        };
        println!(
            "on={}: write p99s {:?} mean {:?}; search p99s {:?} mean {:?}",
            on == 1,
            seen.iter().map(|p| p.0).collect::<Vec<_>>(),
            mean(|p| p.0),
            seen.iter().map(|p| p.1).collect::<Vec<_>>(),
            mean(|p| p.1),
        );
    }
}

/// The peer-view fleets, heartbeat off: off, on, on, off, off, on.
const PEER_VIEW_FLEETS: [bool; 6] = [false, true, true, false, false, true];

#[test]
#[ignore = "a measurement: about forty minutes; run with --ignored --nocapture"]
fn measure_process_fleets_with_the_peer_view_off_and_on() {
    for (fleet, peer_view) in PEER_VIEW_FLEETS.into_iter().enumerate() {
        one_fleet_with(fleet, (false, peer_view), LONG_TURN, true);
    }
}

/// Fleets switched between modes in the switched measurement.
const SWITCHED_FLEETS: usize = 2;

/// Turns a mode in each switched fleet.
const SWITCHED_TURNS: usize = 3;

/// The seed the measurements draw their order from: the time, printed.
fn seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_nanos() as u64
}

/// One fleet kept up under load while its heartbeat mode switches before
/// each turn of `turns` (`true` on): each turn counted for [`LONG_TURN`]
/// after the leases show the mode and a renewal period passes.
fn switched_fleet(fleet: usize, turns: &[bool]) -> Vec<(bool, Taken)> {
    let (cluster, ids, nodes) = boot_fleet(turns[0], false);
    let caller = |i: usize| {
        let node = &nodes[i % FLEET];
        move |m: &str, t: &str, b: Option<&str>| node.call(m, t, b)
    };
    let writers: Vec<_> = (0..WRITERS).map(|w| caller(w * 3 + 1)).collect();
    let searchers: Vec<_> = (0..SEARCHERS).map(|s| caller(s * 5 + 2)).collect();
    with_load(&writers, &searchers, |load| {
        let mut taken = Vec::new();
        for (k, on) in turns.iter().copied().enumerate() {
            if k > 0 {
                put_mode(&cluster, on);
                wait_mode(&cluster, &ids, on);
            }
            std::thread::sleep(Duration::from_millis(TTL_MS / 3) + Duration::from_secs(5));
            let before: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
            let (all, members) = (under(&cluster, ""), under(&cluster, "cluster/members/"));
            let mut t = load.count(LONG_TURN);
            t.reads = under(&cluster, "") - all;
            t.members_reads = under(&cluster, "cluster/members/") - members;
            let after: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
            report(&format!("fleet {fleet} turn {k} on={on}"), &mut t);
            let spent: Vec<u64> = (0..STEPS.len())
                .map(|i| after.iter().zip(&before).map(|(a, b)| a[i] - b[i]).sum())
                .collect();
            println!("  heartbeat over the turn: {STEPS:?} {spent:?}");
            t.assert_answered();
            assert!(
                spent.iter().all(|n| *n == 0),
                "no suspect in a healthy fleet"
            );
            taken.push((on, t));
        }
        taken
    })
}

#[test]
#[ignore = "a measurement: about seventy minutes; run with --ignored --nocapture"]
fn measure_process_fleets_switched_between_modes() {
    let seed = seed();
    let mut p99s: [Vec<(Duration, Duration, u64)>; 2] = [Vec::new(), Vec::new()];
    for fleet in 0..SWITCHED_FLEETS {
        let turns = order_of(SWITCHED_TURNS, seed.wrapping_add(fleet as u64));
        println!("seed {seed} fleet {fleet}: turns {turns:?}");
        for (on, t) in switched_fleet(fleet, &turns) {
            let minutes = t.counted.as_secs_f64() / 60.0;
            p99s[usize::from(on)].push((
                percentile(&t.writes, 99),
                percentile(&t.searches, 99),
                (t.members_reads as f64 / minutes) as u64,
            ));
        }
    }
    for (on, seen) in p99s.iter().enumerate() {
        println!(
            "on={}: (write p99, search p99, members/ reads a minute) {seen:?}",
            on == 1
        );
    }
}
