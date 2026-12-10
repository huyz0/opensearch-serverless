//! A measurement, run by hand: open-loop bulks at a fixed rate into one
//! shard through the shard owner of a booted fleet over the S3 emulator
//! with the Java shell's latency. Prints acked, refused and the first
//! refusal. `LOG_REPRO_NODES` (3), `LOG_REPRO_BULKS_PER_SEC` (100),
//! `LOG_REPRO_DOCS` (10), `LOG_REPRO_SECS` (20).
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: counts and durations of a measurement; an overflow panics the test.
#![allow(clippy::disallowed_methods, clippy::arithmetic_side_effects)]
#![allow(clippy::cast_precision_loss)]

mod suite_rig;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use suite_rig::{Cluster, request, wait_for};

fn knob(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
#[ignore = "a measurement, run by hand"]
fn open_loop_bulks_into_one_shard() {
    let nodes = knob("LOG_REPRO_NODES", 3);
    let rate = knob("LOG_REPRO_BULKS_PER_SEC", 100);
    let each = knob("LOG_REPRO_DOCS", 10);
    let secs = knob("LOG_REPRO_SECS", 20);
    let mut cluster = Cluster::new(10_000, 1, false).expect("the emulator");
    if let Ok(d) = std::env::var("LOG_REPRO_DEPTH") {
        cluster.set("OSS_WRITE_PIPELINE_DEPTH", &d);
    }
    for i in 1..=nodes {
        cluster.add(&format!("n{i}"));
    }
    wait_for("nodes see each other", 60, || {
        (0..nodes as usize).all(|s| cluster.nodes_seen(s) == nodes)
    });
    let created = cluster.call(0, "PUT", "/load", None);
    assert_eq!(created.status, 200, "{}", created.text());
    let first = "{\"index\":{\"_index\":\"load\",\"_id\":\"w\"}}\n{\"n\":0}\n";
    let since = Instant::now();
    while !cluster
        .call(0, "POST", "/_bulk", Some(first))
        .text()
        .contains("\"errors\":false")
    {
        assert!(since.elapsed() < Duration::from_secs(60), "first write");
        std::thread::sleep(Duration::from_millis(200));
    }
    let owner = cluster.owner_slot("load", 0).unwrap_or(0);
    let addr = cluster.node(owner).addr();
    let threads = rate.clamp(4, 100);
    let period = Duration::from_secs_f64(threads as f64 / rate as f64);
    let (puts0, gets0) = (
        cluster.sent(oss_blob::S3Op::Put),
        cluster.sent(oss_blob::S3Op::Get),
    );
    let (acked, failed, next) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let lat = Mutex::new(Vec::new());
    let why = Mutex::new(Vec::new());
    let started = Instant::now();
    let end = started + Duration::from_secs(secs);
    std::thread::scope(|s| {
        for t in 0..threads {
            let (acked, failed, next, lat, why) = (&acked, &failed, &next, &lat, &why);
            s.spawn(move || {
                let mut due = started + period.mul_f64(t as f64 / threads as f64);
                while Instant::now() < end {
                    if let Some(w) = due.checked_duration_since(Instant::now()) {
                        std::thread::sleep(w);
                    }
                    due += period;
                    let from = next.fetch_add(each, Ordering::SeqCst);
                    let mut body = String::new();
                    for id in from..from + each {
                        body.push_str(&format!(
                            "{{\"index\":{{\"_index\":\"load\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id},\"text\":\"{}\"}}\n",
                            "x".repeat(200)
                        ));
                    }
                    let at = Instant::now();
                    let r = request(addr, "POST", "/_bulk", Some(body.as_bytes()));
                    let took = at.elapsed();
                    if r.status == 200 && r.text().contains("\"errors\":false") {
                        acked.fetch_add(each, Ordering::SeqCst);
                        lat.lock().unwrap().push(took);
                    } else {
                        failed.fetch_add(each, Ordering::SeqCst);
                        let mut w = why.lock().unwrap();
                        if w.len() < 3 {
                            w.push((started.elapsed(), r.status, r.text().chars().take(300).collect::<String>()));
                        }
                    }
                }
            });
        }
    });
    let mut lat = lat.into_inner().unwrap();
    lat.sort();
    let pct = |p: usize| lat.get(lat.len().saturating_mul(p) / 100).copied();
    println!(
        "PUT/s {:.2} GET/s {:.2}",
        (cluster.sent(oss_blob::S3Op::Put) - puts0) as f64 / secs as f64,
        (cluster.sent(oss_blob::S3Op::Get) - gets0) as f64 / secs as f64
    );
    println!(
        "acked {}/s failed {} p50 {:?} p99 {:?}\nfirst refusals {:?}",
        acked.load(Ordering::SeqCst) as f64 / secs as f64,
        failed.load(Ordering::SeqCst),
        pct(50),
        pct(99),
        why.lock().unwrap(),
    );
}
