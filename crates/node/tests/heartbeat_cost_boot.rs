//! docs/specs/zone-loss-takeover AC-10 (Z8): what the lease heartbeat costs
//! a booted fleet. Twelve idle nodes in three zones, 60 s leases, are
//! counted over the same window with the heartbeat off and then with
//! `verdict` and the zone verdict on, set through `_cluster/settings`: each
//! node's transport bytes for the heartbeat actions, same-zone and
//! cross-zone, the CPU of the ping and verdict threads, and the process's
//! CPU. The test prints what it saw (provisional: one sandbox, twelve nodes
//! in one process) and holds the cross-zone bytes under the lease-heartbeat
//! limit.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test counts, bytes and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// ARITH: rates are printed as floats.
#![allow(clippy::cast_precision_loss)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]
// procfs files are a few hundred bytes, read whole.
#![allow(clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ebs_rig::until;
use oss_blob::{BlobStore, FsStore};
use oss_format::NodeLease;
use oss_node::boot::Node;
use oss_testkit::TempDir;
use oss_transport::actions::lease::{DEAD_ACTION, HEARTBEAT_ACTION};
use oss_transport::actions::probe::PROBE_ACTION;

const FLEET: usize = 12;

/// How long each mode is counted.
const WINDOW: Duration = Duration::from_secs(60);

/// The lease-heartbeat spec's cross-zone limit, bytes a node an hour.
const CROSS_ZONE_LIMIT: f64 = 10.0 * 1024.0 * 1024.0;

/// The heartbeat's transport actions.
const ACTIONS: [&str; 3] = [HEARTBEAT_ACTION, PROBE_ACTION, DEAD_ACTION];

/// The threads that run the ping and verdict rounds, one of each a node.
const THREADS: [&str; 2] = ["lease-heartbeat", "lease-verdict"];

/// Bytes a node exchanged for the heartbeat actions: same zone, other zones.
#[derive(Debug, Default, Clone, Copy)]
struct Bytes {
    same: u64,
    cross: u64,
}

/// The node's `serverless_cost` section.
fn cost(node: &Node) -> serde_json::Value {
    let stats = support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_cost",
        None,
    );
    let body: serde_json::Value = serde_json::from_str(&stats.text()).unwrap();
    let nodes = body["nodes"].as_object().unwrap();
    assert_eq!(nodes.len(), 1);
    nodes.values().next().unwrap()["serverless_cost"].clone()
}

/// The heartbeat bytes `node` has sent and received so far.
fn heartbeat_bytes(node: &Node) -> Bytes {
    let cost = cost(node);
    let on = |path: &str| -> u64 {
        ACTIONS
            .iter()
            .map(|action| {
                let pair = &cost["transport"][path]["actions"][*action];
                pair["sent"].as_u64().unwrap_or(0) + pair["received"].as_u64().unwrap_or(0)
            })
            .sum()
    };
    Bytes {
        same: on("same_zone"),
        cross: on("cross_zone"),
    }
}

/// The CPU nanoseconds the process's threads named in `names` have run.
fn thread_cpu_nanos(names: &[&str]) -> u64 {
    let mut total = 0;
    for task in std::fs::read_dir("/proc/self/task")
        .expect("procfs")
        .flatten()
    {
        let path = task.path();
        let Ok(comm) = std::fs::read_to_string(path.join("comm")) else {
            continue;
        };
        if !names.contains(&comm.trim()) {
            continue;
        }
        // The first field of schedstat is the time run on a CPU, in ns.
        let ran = std::fs::read_to_string(path.join("schedstat"))
            .ok()
            .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0);
        total += ran;
    }
    total
}

/// The process's user and system CPU so far, in clock ticks.
fn process_cpu_ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("procfs");
    // Fields after the command's closing parenthesis start at the state, the
    // third field: utime and stime are the fourteenth and fifteenth.
    let rest = &stat[stat.rfind(')').expect("comm") + 2..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
}

/// What one window counted, for the whole fleet.
struct Window {
    bytes: Bytes,
    thread_nanos: u64,
    process_ticks: u64,
    took: Duration,
}

fn count_window(nodes: &[Node]) -> Window {
    let before: Vec<Bytes> = nodes.iter().map(heartbeat_bytes).collect();
    let (threads, process, started) = (
        thread_cpu_nanos(&THREADS),
        process_cpu_ticks(),
        Instant::now(),
    );
    std::thread::sleep(WINDOW);
    let took = started.elapsed();
    let (threads, process) = (
        thread_cpu_nanos(&THREADS) - threads,
        process_cpu_ticks() - process,
    );
    let after: Vec<Bytes> = nodes.iter().map(heartbeat_bytes).collect();
    let mut bytes = Bytes::default();
    for (b, a) in before.iter().zip(&after) {
        bytes.same += a.same - b.same;
        bytes.cross += a.cross - b.cross;
    }
    Window {
        bytes,
        thread_nanos: threads,
        process_ticks: process,
        took,
    }
}

/// A node's share of `value` over `took`, scaled to an hour.
fn per_node_hour(value: u64, took: Duration) -> f64 {
    value as f64 / FLEET as f64 * 3600.0 / took.as_secs_f64()
}

fn report(mode: &str, w: &Window) {
    // Clock ticks are 100 a second on Linux.
    let process_ms = w.process_ticks as f64 * 10.0;
    println!(
        "{mode}: heartbeat bytes a node an hour: same zone {:.0}, cross zone {:.0}; \
         ping and verdict threads {:.3} ms CPU a node a minute; process {:.0} ms CPU \
         over {:.1} s ({:.2}% of a core a node)",
        per_node_hour(w.bytes.same, w.took),
        per_node_hour(w.bytes.cross, w.took),
        w.thread_nanos as f64 / 1e6 / FLEET as f64 * 60.0 / w.took.as_secs_f64(),
        process_ms,
        w.took.as_secs_f64(),
        process_ms / 1000.0 / w.took.as_secs_f64() / FLEET as f64 * 100.0,
    );
}

/// The lease node `id` holds in the store now.
fn lease(store: &Arc<dyn BlobStore>, id: &str) -> Option<NodeLease> {
    let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
    let read = store
        .read_register(&format!("cluster/members/lease-{id}"), &mut buf)
        .ok()??;
    NodeLease::parse(&buf[..read.len]).ok()
}

#[test]
#[ignore = "a measurement: about four minutes; run with --ignored --nocapture"]
fn measure_what_the_heartbeat_costs_an_idle_fleet() {
    ebs_rig::ZONES.store(3, Ordering::Relaxed);
    ebs_rig::LEASE_TTL_MILLIS.store(60_000, Ordering::Relaxed);
    {
        // The fleet starts with the heartbeat off, then turns it on.
        let mut extra = ebs_rig::EXTRA
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        extra.clear();
        extra.push(("serverless.lease.heartbeat", "off"));
        extra.push(("serverless.lease.heartbeat.zone_verdict", "false"));
    }
    let dir = TempDir::new("heartbeat-cost");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let ids: Vec<String> = (0..FLEET).map(|i| format!("n{}", i + 1)).collect();
    let nodes: Vec<Node> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| ebs_rig::zoned(&store, dir.path(), id, &format!("az{}", i % 3 + 1)))
        .collect();
    // Every node has joined and settled before the first window.
    assert!(until(60, || ids
        .iter()
        .all(|id| lease(&store, id).is_some())));
    std::thread::sleep(Duration::from_secs(10));
    let off = count_window(&nodes);
    report("off", &off);

    let on = r#"{"persistent":{"serverless.lease.heartbeat":"verdict","serverless.lease.heartbeat.zone_verdict":true}}"#;
    let set = support::request(
        nodes[0].addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    // Every lease carries the heartbeat role, then every view has read them
    // (a refresh is a third of the lease time) before the second window.
    assert!(until(90, || ids.iter().all(|id| {
        lease(&store, id).is_some_and(|l| l.roles().iter().any(|r| r == "heartbeat"))
    })));
    std::thread::sleep(Duration::from_secs(25));
    let verdict = count_window(&nodes);
    report("verdict + zone verdict", &verdict);

    assert_eq!(
        off.bytes.same + off.bytes.cross,
        0,
        "the heartbeat off sends nothing"
    );
    assert!(
        verdict.bytes.same > 0 && verdict.bytes.cross > 0,
        "pings cross zones and stay in them: {:?}",
        verdict.bytes
    );
    let cross = per_node_hour(verdict.bytes.cross, verdict.took);
    assert!(
        cross < CROSS_ZONE_LIMIT,
        "cross-zone heartbeat bytes a node an hour: {cross:.0}"
    );
}
