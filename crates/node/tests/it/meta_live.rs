//! docs/specs/meta-live-propagation: real nodes on one store behind an S3
//! front end change a cluster setting and every node is timed until it
//! reads the change, with the hint relay, with the hints lost (the digest
//! probe alone), and for a node no peer can reach (its own poll alone).
//! `META_LIVE_NODES` sets the node count (default 6).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: millisecond and tick sums over a handful of small counters.
#![allow(clippy::arithmetic_side_effects)]

use crate::suite_rig;

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_node::writer::RefreshVisibility::{self, Everywhere, Owner};
use suite_rig::{Cluster, wait_for};

/// The probe interval of every node but the unreachable one.
const PROBE_MS: u64 = 1_000;
/// The unreachable node's own settings poll.
const ISOLATED_POLL_MS: u64 = 4_000;

/// Process CPU time in clock ticks (100 a second), user plus system.
fn cpu_ticks() -> u64 {
    use std::io::Read;
    let mut buf = [0u8; 2048];
    let mut len = 0;
    if let Ok(mut file) = std::fs::File::open("/proc/self/stat") {
        len = file.read(&mut buf).unwrap_or(0);
    }
    let stat = String::from_utf8_lossy(buf.get(..len).unwrap_or_default()).into_owned();
    let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let fields: Vec<&str> = after.split_whitespace().collect();
    let at = |i: usize| {
        fields
            .get(i)
            .and_then(|f| f.parse::<u64>().ok())
            .unwrap_or(0)
    };
    at(11) + at(12)
}

/// What one change cost and how long each node took to read it.
struct Spread {
    millis: Vec<u128>,
    requests: u64,
    cpu_ticks: u64,
}

impl Spread {
    fn slowest(&self) -> u128 {
        self.millis.iter().copied().max().unwrap_or(0)
    }
    fn fastest(&self) -> u128 {
        self.millis.iter().copied().min().unwrap_or(0)
    }
}

/// Sets visibility to `want` through slot 0 and times the nodes in `slots`.
fn change(cluster: &Cluster, slots: &[usize], want: RefreshVisibility) -> Spread {
    let word = if want == Everywhere {
        "everywhere"
    } else {
        "owner"
    };
    let (requests_before, _) = cluster.sent_total();
    let cpu_before = cpu_ticks();
    let body = format!(r#"{{"persistent":{{"serverless.search.refresh_visibility":"{word}"}}}}"#);
    let started = Instant::now();
    let put = cluster.call(0, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(put.status, 200, "{}", put.text());
    let mut millis = vec![None; slots.len()];
    while millis.iter().any(Option::is_none) {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "nodes still behind: {millis:?}"
        );
        for (at, slot) in slots.iter().enumerate() {
            if millis[at].is_none() && cluster.node(*slot).refresh_visibility() == Some(want) {
                millis[at] = Some(started.elapsed().as_millis());
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let (requests_after, _) = cluster.sent_total();
    Spread {
        millis: millis.into_iter().flatten().collect(),
        requests: requests_after - requests_before,
        cpu_ticks: cpu_ticks() - cpu_before,
    }
}

fn report(what: &str, nodes: usize, spread: &Spread) {
    eprintln!(
        "META-LIVE {what}: {nodes} nodes, first {} ms, last {} ms, {} S3 requests, {} CPU ms",
        spread.fastest(),
        spread.slowest(),
        spread.requests,
        spread.cpu_ticks * 10
    );
}

#[test]
fn a_settings_change_reaches_every_node_by_hint_digest_and_poll() {
    let nodes: usize = std::env::var("META_LIVE_NODES")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(6);
    let mut cluster = Cluster::new(60_000, 10, false).expect("a store");
    // The hint is the only fast path: the polls are an hour away.
    cluster.set("OSS_CLUSTER_SETTINGS_POLL_MS", "3600000");
    cluster.set("OSS_META_PROBE_MS", &PROBE_MS.to_string());
    cluster.set("OSS_TAIL_OVERLAY", "true");
    cluster.set("OSS_REFRESH_VISIBILITY", "owner");
    cluster.set("OSS_LEASE_REFRESH_MS", "500");
    // The node that takes the write also polls fast, as the one node a lost
    // hint still reached; the others only hear of it from a peer.
    cluster.set("OSS_CLUSTER_SETTINGS_POLL_MS", "200");
    cluster.add("n0");
    cluster.set("OSS_CLUSTER_SETTINGS_POLL_MS", "3600000");
    for i in 1..nodes - 1 {
        cluster.add(&format!("n{i}"));
    }
    // The last node advertises an address nothing listens on, never probes
    // within the run, and polls every few seconds: only its poll can reach it.
    cluster.set("OSS_ADVERTISE_ADDR", "127.0.0.1:1");
    cluster.set("OSS_META_PROBE_MS", "3600000");
    cluster.set(
        "OSS_CLUSTER_SETTINGS_POLL_MS",
        &ISOLATED_POLL_MS.to_string(),
    );
    cluster.add("isolated");
    wait_for("every node sees all", 60, || {
        (0..nodes).all(|s| cluster.nodes_seen(s) == nodes as u64)
    });
    let linked: Vec<usize> = (1..nodes - 1).collect();
    let all: Vec<usize> = (0..nodes).collect();
    let lone = nodes - 1;

    // The hint and its relay.
    let hinted = change(&cluster, &linked, Everywhere);
    report("hint relay", linked.len(), &hinted);
    assert!(hinted.slowest() < 5_000, "hint relay: {:?}", hinted.millis);

    // The unreachable node still arrives, on its own poll.
    wait_for("the isolated node's poll catches up", 60, || {
        cluster.node(lone).refresh_visibility() == Some(Everywhere)
    });
    let polled = change(&cluster, &all, Owner);
    report("hint relay plus one unreachable node", nodes, &polled);
    let lone_ms = polled.millis[lone];
    assert!(
        lone_ms < u128::from(ISOLATED_POLL_MS) * 2 + 3_000,
        "the unreachable node took {lone_ms} ms"
    );

    // Every hint lost: the digest probes carry it.
    oss_meta::set_change_hook(Arc::new(|_| {}));
    let probed = change(&cluster, &linked, Everywhere);
    report("hints lost, digest probe only", linked.len(), &probed);
    assert!(
        probed.slowest() < PROBE_MS as u128 * 20,
        "digest: {:?}",
        probed.millis
    );
}
