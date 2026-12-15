//! docs/specs/zone-loss-takeover AC-14 (Z11): write and search latency of a loaded
//! fleet with the lease heartbeat off and on. Twelve nodes in three zones in
//! one process, 60 s leases. Writers and searchers run without a pause;
//! the heartbeat is switched off and on (`verdict` with the zone verdict)
//! through `_cluster/settings` in turns, and each turn is counted once the
//! switch has reached every lease. The test prints what it saw
//! (provisional: one sandbox, every node in one process) and holds that
//! every write and search was answered.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ebs_rig::until;
use oss_blob::{BlobStore, FsStore};
use oss_format::NodeLease;
use oss_node::boot::Node;
use oss_testkit::TempDir;

const FLEET: usize = 12;

/// How long each turn is counted.
const TURN: Duration = Duration::from_secs(40);

/// The turns, `true` with the heartbeat on: off-on-on-off-on-off-off-on,
/// so a drift that grows with time (the index grows) falls alike on both
/// modes.
const TURNS: [bool; 8] = [false, true, true, false, true, false, false, true];

const WRITERS: usize = 4;
const SEARCHERS: usize = 2;

/// Latencies taken in the turn being counted, and requests not answered
/// with a success.
#[derive(Default)]
struct Taken {
    writes: Vec<Duration>,
    searches: Vec<Duration>,
    failed: Vec<String>,
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let at = (sorted.len() * p / 100).min(sorted.len().saturating_sub(1));
    sorted.get(at).copied().unwrap_or_default()
}

/// The lease node `id` holds in the store now.
fn lease(store: &Arc<dyn BlobStore>, id: &str) -> Option<NodeLease> {
    let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
    let read = store
        .read_register(&format!("cluster/members/lease-{id}"), &mut buf)
        .ok()??;
    NodeLease::parse(&buf[..read.len]).ok()
}

fn heartbeat(node: &Node, on: bool) {
    let body = if on {
        r#"{"persistent":{"serverless.lease.heartbeat":"verdict","serverless.lease.heartbeat.zone_verdict":true}}"#
    } else {
        r#"{"persistent":{"serverless.lease.heartbeat":"off","serverless.lease.heartbeat.zone_verdict":false}}"#
    };
    let set = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
}

fn report(mode: &str, t: &mut Taken) {
    t.writes.sort();
    t.searches.sort();
    println!(
        "{mode}: {} bulk writes p50 {:?} p99 {:?}; {} searches p50 {:?} p99 {:?}",
        t.writes.len(),
        percentile(&t.writes, 50),
        percentile(&t.writes, 99),
        t.searches.len(),
        percentile(&t.searches, 50),
        percentile(&t.searches, 99),
    );
}

#[test]
#[ignore = "a measurement: about ten minutes; run with --ignored --nocapture"]
fn measure_write_and_search_latency_with_the_heartbeat_off_and_on() {
    ebs_rig::ZONES.store(3, Ordering::Relaxed);
    ebs_rig::LEASE_TTL_MILLIS.store(60_000, Ordering::Relaxed);
    ebs_rig::EXTRA
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    let dir = TempDir::new("heartbeat-load");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let ids: Vec<String> = (0..FLEET).map(|i| format!("n{}", i + 1)).collect();
    let nodes: Vec<Node> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| ebs_rig::zoned(&store, dir.path(), id, &format!("az{}", i % 3 + 1)))
        .collect();
    assert!(until(60, || ids
        .iter()
        .all(|id| lease(&store, id).is_some())));
    let made = support::request(
        nodes[0].addr(),
        "PUT",
        "/load",
        Some(br#"{"settings":{"index":{"number_of_shards":6}},"mappings":{"properties":{"n":{"type":"integer"},"t":{"type":"text"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());

    let taken = Mutex::new(Taken::default());
    let (counting, stop) = (AtomicBool::new(false), AtomicBool::new(false));
    let next = AtomicUsize::new(0);
    let mut by_mode: [Taken; 2] = [Taken::default(), Taken::default()];
    std::thread::scope(|scope| {
        for w in 0..WRITERS {
            let (taken, counting, stop, next, nodes) = (&taken, &counting, &stop, &next, &nodes);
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
                    let node = &nodes[(w * 3 + 1) % FLEET];
                    let started = Instant::now();
                    let r = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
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
            let (taken, counting, stop, nodes) = (&taken, &counting, &stop, &nodes);
            scope.spawn(move || {
                let query = br#"{"query":{"match":{"t":"word7"}},"size":10}"#;
                while !stop.load(Ordering::Relaxed) {
                    let node = &nodes[(s * 5 + 2) % FLEET];
                    let started = Instant::now();
                    let r = support::request(node.addr(), "POST", "/load/_search", Some(query));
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
        for (turn, on) in TURNS.into_iter().enumerate() {
            heartbeat(&nodes[0], on);
            // Every lease says the switch (a node adds or drops the role at
            // its next renewal), then a refresh and two ping rounds.
            assert!(until(90, || ids.iter().all(|id| {
                lease(&store, id).is_some_and(|l| l.roles().iter().any(|r| r == "heartbeat") == on)
            })));
            std::thread::sleep(Duration::from_secs(25));
            counting.store(true, Ordering::Relaxed);
            std::thread::sleep(TURN);
            counting.store(false, Ordering::Relaxed);
            let mut t = std::mem::take(&mut *taken.lock().unwrap());
            report(&format!("turn {turn} on={on}"), &mut t);
            let into = &mut by_mode[usize::from(on)];
            into.writes.extend(t.writes);
            into.searches.extend(t.searches);
            into.failed.extend(t.failed);
        }
        stop.store(true, Ordering::Relaxed);
    });
    let [mut off, mut on] = by_mode;
    report("off", &mut off);
    report("verdict + zone verdict", &mut on);
    for t in [&off, &on] {
        assert!(
            t.failed.is_empty(),
            "{:?}",
            &t.failed[..t.failed.len().min(3)]
        );
        assert!(!t.writes.is_empty() && !t.searches.is_empty());
    }
}
