//! docs/specs/hybrid-quorum-log AC-5: the same open-loop load on a
//! `hybrid` index created with `index.serverless.write_log: s3` and one
//! with `quorum`, run by hand (`cargo test --release -p oss-node
//! --all-features --test hybrid_quorum_log_measure -- --ignored
//! --nocapture`; seconds a cell from `HYBRID_QUORUM_MEASURE_SECS`, default
//! 30). Three nodes in three zones over the S3 emulator behind its HTTP
//! front end with the Java shell's latency profile; every node in one
//! process, so peer round trips are loopback: quorum ack figures are a
//! floor. Provisional.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod suite_rig;

// The probes' acknowledgement log is the refresh-gate measurement's; only
// its numbers and percentiles are used here.
#[path = "refresh_gate_rig/mod.rs"]
#[allow(dead_code)]
mod probe;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_blob::S3Op;
use probe::{cpu_seconds, ms, number, percentile};
use suite_rig::{Cluster, request, wait_for};

/// Bytes of the `text` field of each document.
const TEXT_BYTES: usize = 200;
/// Transport frame and signature an append costs a peer, as measured by
/// docs/specs/ebs-quorum-measure (5c): 279 B a call.
const APPEND_OVERHEAD: u64 = 279;

struct Figures {
    acked: u64,
    failed: u64,
    elapsed: f64,
    lat: Vec<Duration>,
    puts: u64,
    gets: u64,
    body_bytes: u64,
    landed: u64,
    idle_puts: f64,
    first_failure: Option<String>,
    cpu: f64,
}

fn stats(cluster: &Cluster, slot: usize) -> String {
    cluster
        .call(
            slot,
            "GET",
            "/_nodes/_local/stats/serverless_quorum_log",
            None,
        )
        .text()
}

/// Three nodes in three zones, the quorum log on everywhere.
fn fleet(dir: &std::path::Path) -> Cluster {
    let mut cluster = Cluster::new(10_000, 1, false).expect("the emulator");
    for (key, value) in [
        ("cluster.routing.allocation.disk.threshold_enabled", "false"),
        ("cluster.routing.allocation.awareness.attributes", "zone"),
        ("serverless.wal.node_log.quorum.replica.enabled", "true"),
        ("serverless.wal.node_log.quorum.enabled", "true"),
    ] {
        cluster.put_setting(key, value);
    }
    // What a node reads from the register once at start, a booted node's
    // `persisted::node_config` does; the rig's configuration answers it
    // from its own variables.
    for (key, value) in [
        ("cluster.routing.allocation.awareness.attributes", "zone"),
        ("serverless.wal.node_log.quorum.replica.enabled", "true"),
        ("serverless.wal.node_log.quorum.enabled", "true"),
    ] {
        cluster.set(key, value);
    }
    for (id, zone) in [("n1", "az1"), ("n2", "az2"), ("n3", "az3")] {
        cluster.set("OSS_LOCAL_COPY_DIR", &dir.join(id).display().to_string());
        cluster.set("OSS_LOCAL_COPY_BYTES", "4294967296");
        cluster.set("OSS_LOCAL_COPY_MAX_EXTENTS", "100000");
        cluster.set("OSS_NODE_ATTR_ZONE", zone);
        cluster.add(id);
    }
    wait_for("every node sees three", 60, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    cluster
}

/// `docs_per_sec` documents a second, `each` a bulk, into a fresh index
/// on `log` publishing every `refresh`, for `secs`, through the shard
/// owner's node.
fn run(cluster: &Cluster, log: &str, refresh: &str, docs_per_sec: u64, secs: u64) -> Figures {
    let index = format!("load-{log}-{docs_per_sec}");
    let body = format!(
        r#"{{"settings":{{"index.serverless.write_log":"{log}","index.refresh_interval":"{refresh}"}}}}"#
    );
    let created = cluster.call(0, "PUT", &format!("/{index}"), Some(&body));
    assert_eq!(created.status, 200, "{}", created.text());
    // The first write places the shard; then the load goes to its owner.
    let first = format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"w\"}}}}\n{{\"n\":0}}\n");
    let since = Instant::now();
    loop {
        let reply = cluster.call(0, "POST", "/_bulk", Some(&first)).text();
        if reply.contains("\"errors\":false") {
            break;
        }
        assert!(
            since.elapsed() < Duration::from_secs(60),
            "the first write: {reply} / {:?}",
            (0..3).map(|s| stats(cluster, s)).collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let owner = cluster.owner_slot(&index, 0).unwrap_or(0);
    let addr = cluster.node(owner).addr();
    let each = if docs_per_sec <= 10 { 1 } else { 10 };
    let bulks_per_sec = docs_per_sec / each;
    let threads = bulks_per_sec.clamp(4, 100);
    let period = Duration::from_secs_f64(threads as f64 / bulks_per_sec as f64);
    // The fleet's own PUTs (leases, membership) over 10 idle seconds, so
    // the load's share can be told apart.
    let idle0 = cluster.sent(S3Op::Put);
    std::thread::sleep(Duration::from_secs(10));
    let idle_puts = (cluster.sent(S3Op::Put) - idle0) as f64 / 10.0;
    let landed0: u64 = (0..3)
        .map(|s| number(&stats(cluster, s), "\"writer\":{", "landed").unwrap_or(0))
        .sum();
    let (puts0, gets0) = (
        cluster.sent(S3Op::Put),
        cluster.sent(S3Op::Get) + cluster.sent(S3Op::GetRange),
    );
    let (acked, failed, bytes) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let next = AtomicU64::new(0);
    let lat = Mutex::new(Vec::new());
    let first_failure = Mutex::new(None);
    let cpu0 = cpu_seconds();
    let started = Instant::now();
    let end = started + Duration::from_secs(secs);
    std::thread::scope(|s| {
        for t in 0..threads {
            let (acked, failed, bytes, next, lat, index, first_failure) =
                (&acked, &failed, &bytes, &next, &lat, &index, &first_failure);
            s.spawn(move || {
                let mut due = started + period.mul_f64(t as f64 / threads as f64);
                while Instant::now() < end {
                    if let Some(wait) = due.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                    }
                    due += period;
                    let from = next.fetch_add(each, Ordering::SeqCst);
                    let mut body = String::new();
                    for id in from..from + each {
                        body.push_str(&format!(
                            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id},\"text\":\"{}\"}}\n",
                            "x".repeat(TEXT_BYTES)
                        ));
                    }
                    let at = Instant::now();
                    let reply = request(addr, "POST", "/_bulk", Some(body.as_bytes()));
                    let took = at.elapsed();
                    if reply.status == 200 && reply.text().contains("\"errors\":false") {
                        acked.fetch_add(each, Ordering::SeqCst);
                        bytes.fetch_add(body.len() as u64, Ordering::SeqCst);
                        lat.lock().unwrap().push(took);
                    } else {
                        failed.fetch_add(each, Ordering::SeqCst);
                        let mut first = first_failure.lock().unwrap();
                        if first.is_none() {
                            let text = reply.text();
                            *first = Some(text.chars().take(400).collect());
                        }
                    }
                }
            });
        }
    });
    let elapsed = started.elapsed().as_secs_f64();
    let landed: u64 = (0..3)
        .map(|s| number(&stats(cluster, s), "\"writer\":{", "landed").unwrap_or(0))
        .sum();
    let mut lat = lat.into_inner().unwrap();
    lat.sort();
    Figures {
        acked: acked.load(Ordering::SeqCst),
        failed: failed.load(Ordering::SeqCst),
        elapsed,
        lat,
        puts: cluster.sent(S3Op::Put) - puts0,
        gets: cluster.sent(S3Op::Get) + cluster.sent(S3Op::GetRange) - gets0,
        body_bytes: bytes.load(Ordering::SeqCst),
        landed: landed - landed0,
        idle_puts,
        first_failure: first_failure.into_inner().unwrap(),
        cpu: (cpu_seconds() - cpu0) / 3.0,
    }
}

#[test]
#[ignore = "measurement, run by hand"]
fn the_same_load_on_the_s3_log_and_the_quorum_log() {
    let secs: u64 = std::env::var("HYBRID_QUORUM_MEASURE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    println!(
        "| log | refresh | docs/s asked | docs/s acked | failed | bulk p50 / p99 ms | PUT/s (idle fleet) | GET/s | quorum appends/s | est. cross-zone KB/s | est. cross-zone $/month at $0.02/GB | PUT $/month at $0.005/1k | CPU s/s/node |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for docs_per_sec in [10, 100, 1000] {
        // The quorum log makes no log PUT, so the publish interval sets
        // its S3 writes: also at 10 s and 30 s.
        let cells = std::env::var("HYBRID_QUORUM_MEASURE_ONLY").ok();
        for (log, refresh) in [
            ("s3", "1s"),
            ("quorum", "1s"),
            ("quorum", "10s"),
            ("quorum", "30s"),
        ] {
            if cells.as_deref().is_some_and(|only| only != log) {
                continue;
            }
            // A fresh fleet a cell, so no other index's publishing counts.
            let dir = oss_testkit::TempDir::new("hybrid-quorum-measure");
            let cluster = fleet(dir.path());
            let f = run(&cluster, log, refresh, docs_per_sec, secs);
            // Each logged byte goes to two peers in other zones; the
            // writer's own replica is local. The bulk body stands for the
            // logged bytes (records carry the source plus a few fields).
            let cross = if log == "quorum" {
                2 * (f.body_bytes + APPEND_OVERHEAD * f.landed)
            } else {
                0
            };
            let month = 30.0 * 86_400.0;
            let cross_rate = cross as f64 / f.elapsed;
            println!(
                "| {log} | {refresh} | {docs_per_sec} | {:.0} | {} | {:.1} / {:.1} | {:.2} ({:.2}) | {:.2} | {:.1} | {:.1} | {:.2} | {:.2} | {:.2} |",
                f.acked as f64 / f.elapsed,
                f.failed,
                ms(percentile(&f.lat, 50)),
                ms(percentile(&f.lat, 99)),
                f.puts as f64 / f.elapsed,
                f.idle_puts,
                f.gets as f64 / f.elapsed,
                f.landed as f64 / f.elapsed,
                cross_rate / 1024.0,
                cross_rate * month / 1e9 * 0.02,
                f.puts as f64 / f.elapsed * month / 1000.0 * 0.005,
                f.cpu / f.elapsed,
            );
            if let Some(why) = &f.first_failure {
                println!("<!-- {log} {refresh} {docs_per_sec}: first failure {why} -->");
            }
        }
    }
}
