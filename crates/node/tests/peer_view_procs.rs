//! docs/specs/peer-view: the store's members reads and the transport bytes
//! of idle fleets of node processes in three zones over the S3 emulator,
//! 60 s leases, with `serverless.lease.peer_view` off and on; then the same
//! counts while one node's lease runs down after it is killed, when every
//! view holding its copy is refused for the store (provisional: one
//! sandbox). And the renewals of a fleet whose digest writer, asked first
//! for views, stops answering.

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

use std::time::{Duration, Instant};

use proc_fleet::{TTL_MS, boot_fleet_of, number};
use proc_rig::Proc;
use suite_rig::Cluster;

/// How long each fleet is counted idle.
const TURN: Duration = Duration::from_secs(180);

/// How long the fleet is counted after one node is killed: past its
/// lease's end and a refresh period after.
const AFTER_KILL: Duration = Duration::from_secs(90);

/// The twelve-node fleets, the peer view on or off, in an order neither
/// mode always leads.
const TWELVE: [(usize, bool); 4] = [(12, false), (12, true), (12, true), (12, false)];

/// One fleet a mode of 20 nodes, which the digest's fast pace covers.
const TWENTY: [(usize, bool); 2] = [(20, false), (20, true)];

/// The store's reads of keys under `cluster/members/`.
fn members_reads(cluster: &Cluster) -> u64 {
    cluster
        .reads_by_key()
        .into_iter()
        .filter(|(_, key, _)| key.starts_with("cluster/members/"))
        .map(|(_, _, n)| n)
        .sum()
}

/// The transport bytes and messages the nodes still running sent.
fn sent(nodes: &[Proc], skip: Option<usize>) -> (u64, u64) {
    let mut total = (0, 0);
    for (i, node) in nodes.iter().enumerate() {
        if Some(i) == skip {
            continue;
        }
        let stats = node.call("GET", "/_nodes/_local/stats", None);
        assert_eq!(stats.status, 200, "{}", stats.text());
        let text = stats.text();
        let (_, transport) = text
            .split_once("\"transport\":")
            .expect("the stats have transport counts");
        total.0 += number(transport, "tx_size_in_bytes").expect("bytes sent");
        total.1 += number(transport, "tx_count").expect("messages sent");
    }
    total
}

/// The peer view counts of `node`: taken, refused, unanswered, the summed
/// age of views taken in millis, served.
fn views(node: &Proc) -> [u64; 5] {
    let stats = node.call("GET", "/_nodes/_local/stats/serverless_cost", None);
    assert_eq!(stats.status, 200, "{}", stats.text());
    let text = stats.text();
    let (_, counts) = text
        .split_once("\"peer_view\":")
        .expect("the cost section has peer view counts");
    [
        "taken",
        "refused",
        "unanswered",
        "taken_age_millis",
        "served",
    ]
    .map(|name| number(counts, name).expect("a count"))
}

/// Members reads, transport KB and transport messages a minute over `turn`;
/// and, printed, the views taken, refused and unanswered a minute, their
/// mean age, and the views the digest writer (`nodes[0]`) served a minute.
fn count(cluster: &Cluster, nodes: &[Proc], skip: Option<usize>, turn: Duration) -> [f64; 3] {
    let (reads, (bytes, messages)) = (members_reads(cluster), sent(nodes, skip));
    let running = |i: &usize| Some(*i) != skip;
    let before: Vec<[u64; 5]> = (0..nodes.len())
        .filter(running)
        .map(|i| views(&nodes[i]))
        .collect();
    let started = Instant::now();
    std::thread::sleep(turn);
    let minutes = started.elapsed().as_secs_f64() / 60.0;
    let after: Vec<[u64; 5]> = (0..nodes.len())
        .filter(running)
        .map(|i| views(&nodes[i]))
        .collect();
    let mut spent = [0_u64; 5];
    for (b, a) in before.iter().zip(&after) {
        for k in 0..5 {
            spent[k] += a[k] - b[k];
        }
    }
    let writer = after[0][4] - before[0][4];
    println!(
        "  views a minute: taken {:.1}, refused {:.1}, unanswered {:.1}; mean age taken {:.0} ms; \
         served by the digest writer {:.1}",
        spent[0] as f64 / minutes,
        spent[1] as f64 / minutes,
        spent[2] as f64 / minutes,
        spent[3] as f64 / spent[0].max(1) as f64,
        writer as f64 / minutes
    );
    let (bytes_after, messages_after) = sent(nodes, skip);
    [
        (members_reads(cluster) - reads) as f64 / minutes,
        (bytes_after - bytes) as f64 / 1024.0 / minutes,
        (messages_after - messages) as f64 / minutes,
    ]
}

/// Each fleet counted idle, then with one node killed.
fn measure(fleets: &[(usize, bool)]) {
    for (fleet, &(size, peer_view)) in fleets.iter().enumerate() {
        // The shipped heartbeat mode (verdict and zone verdict on).
        let (cluster, _ids, nodes) = boot_fleet_of(size, true, peer_view);
        std::thread::sleep(Duration::from_millis(TTL_MS / 3) + Duration::from_secs(5));
        let [reads, kb, messages] = count(&cluster, &nodes, None, TURN);
        println!(
            "fleet {fleet} nodes={size} peer_view={peer_view}: idle {reads:.1} members reads, \
             {kb:.1} KB in {messages:.1} transport messages a minute"
        );
        let killed = size / 2;
        nodes[killed].signal("KILL");
        let [reads, kb, messages] = count(&cluster, &nodes, Some(killed), AFTER_KILL);
        println!(
            "fleet {fleet} nodes={size} peer_view={peer_view}: one killed {reads:.1} members \
             reads, {kb:.1} KB in {messages:.1} transport messages a minute"
        );
    }
}

#[test]
#[ignore = "a measurement: about twenty-five minutes; run with --ignored --nocapture"]
fn measure_twelve_node_fleets_with_the_peer_view_off_and_on() {
    measure(&TWELVE);
}

#[test]
#[ignore = "a measurement: about fifteen minutes; run with --ignored --nocapture"]
fn measure_twenty_node_fleets_with_the_peer_view_off_and_on() {
    measure(&TWENTY);
}

/// Each node's renewals (its stored expiry less the lease time) seen in
/// the store while polling every second for `watch`.
fn renewals(cluster: &Cluster, ids: &[String], watch: Duration) -> Vec<Vec<u64>> {
    let mut seen: Vec<Vec<u64>> = vec![Vec::new(); ids.len()];
    let started = Instant::now();
    while started.elapsed() < watch {
        for (i, id) in ids.iter().enumerate() {
            let text = cluster
                .register_text(&format!("cluster/members/lease-{id}"))
                .expect("a lease");
            let expires = number(&text, "expires_at_millis").expect("an expiry");
            let renewed = expires - TTL_MS;
            if seen[i].last() != Some(&renewed) {
                seen[i].push(renewed);
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    seen
}

#[test]
fn a_digest_writer_that_stops_answering_views_delays_no_renewal() {
    let (cluster, ids, nodes) = boot_fleet_of(6, true, true);
    std::thread::sleep(Duration::from_millis(TTL_MS / 3) + Duration::from_secs(5));
    // p0 writes the digest and is asked first by p3, of its zone: stopped,
    // it accepts connections and answers nothing.
    let asking = views(&nodes[3]);
    nodes[0].signal("STOP");
    let seen = renewals(&cluster, &ids, Duration::from_secs(75));
    let asked = views(&nodes[3]);
    nodes[0].signal("CONT");
    let period = TTL_MS / 3;
    for (i, renewed) in seen.iter().enumerate().skip(1) {
        let gaps: Vec<u64> = renewed.windows(2).map(|w| w[1] - w[0]).collect();
        println!("{}: renewal gaps {gaps:?} ms", ids[i]);
        assert!(gaps.len() >= 3, "{} renewed: {gaps:?}", ids[i]);
        assert!(
            gaps.iter().all(|g| *g <= period + 5_000),
            "{} renewed late with the writer stopped: {gaps:?}",
            ids[i]
        );
    }
    assert!(
        asked[2] > asking[2],
        "p3 asked the stopped writer and had no answer: {asking:?} then {asked:?}"
    );
}
