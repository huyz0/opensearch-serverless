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

use load_rig::{INDEX, report, with_load};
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

/// One fleet started with the heartbeat `on` or off, counted for a turn:
/// what it took, and each node's heartbeat counts over the turn.
fn one_fleet(fleet: usize, on: bool) {
    let cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    cluster.put_setting("serverless.lease.ttl_millis", &TTL_MS.to_string());
    cluster.put_setting(
        "serverless.lease.heartbeat",
        if on { "verdict" } else { "off" },
    );
    cluster.put_setting(
        "serverless.lease.heartbeat.zone_verdict",
        if on { "true" } else { "false" },
    );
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
    // A node says it answers heartbeats at its first renewal after it reads
    // the mode; then a refresh and two ping rounds.
    wait_for("every lease shows the mode", 90, || {
        ids.iter().all(|id| {
            cluster
                .register_text(&format!("cluster/members/lease-{id}"))
                .is_some_and(|l| l.contains("\"heartbeat\"") == on)
        })
    });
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
        let shapes = by_shape(&cluster);
        let mut t = load.count(TURN);
        let minutes = t.counted.as_secs_f64() / 60.0;
        print_shapes(&shapes, &by_shape(&cluster), minutes);
        t.reads = under(&cluster, "") - all;
        t.members_reads = under(&cluster, "cluster/members/") - members;
        let after: Vec<[u64; 5]> = nodes.iter().map(heartbeat_counts).collect();
        (t, before, after)
    });
    report(&format!("fleet {fleet} on={on}"), &mut t);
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
}

#[test]
#[ignore = "a measurement: about twenty minutes; run with --ignored --nocapture"]
fn measure_process_fleets_with_the_heartbeat_off_and_on() {
    for (fleet, on) in FLEETS.into_iter().enumerate() {
        one_fleet(fleet, on);
    }
}
