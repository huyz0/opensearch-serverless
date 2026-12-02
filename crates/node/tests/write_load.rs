//! A measurement, run by hand: bulk writes through a booted node on the fs
//! store, concurrent clients, docs per second and the latency of a bulk.
//! `cargo test -p oss-node --release --all-features --test write_load --
//! --ignored --nocapture`. Knobs: `OSS_LOAD_DOCS` (documents a bulk, 500),
//! `OSS_LOAD_BULKS` (bulks a client, 20), `OSS_LOAD_CLIENTS` (4), `OSS_LOAD_SHARDS` (4),
//! `OSS_LOAD_INTERVAL_MS` (a bulk every so many ms a client; 0 re-writes on ack),
//! and `OSS_LOG_WINDOW_MILLIS` passed to the node.
#![cfg(feature = "writer")]
// ARITH: counts and microseconds from a measurement; an overflow panics the
// test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use std::time::Instant;

use oss_node::boot::{NodeConfig, start};
use oss_testkit::TempDir;

fn knob(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn doc(i: usize) -> String {
    format!(
        "{{\"@timestamp\":\"2026-12-01T10:{:02}:{:02}Z\",\"level\":\"{}\",\"host\":\"web-{}\",\
         \"message\":\"GET /api/v1/items/{i} returned {} in {} ms for user {}\",\
         \"status\":{},\"bytes\":{}}}",
        (i / 60) % 60,
        i % 60,
        ["INFO", "WARN", "ERROR"][i % 3],
        i % 40,
        [200, 404, 500][i % 3],
        i % 900,
        i % 5000,
        [200, 404, 500][i % 3],
        i * 13 % 100_000,
    )
}

#[test]
#[ignore = "a measurement, run by hand"]
fn bulk_writes_through_a_node() {
    let docs = knob("OSS_LOAD_DOCS", 500);
    let bulks = knob("OSS_LOAD_BULKS", 20);
    let clients = knob("OSS_LOAD_CLIENTS", 4);
    let dir = TempDir::new("write-load");
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_LOG_WINDOW_MILLIS" | "OSS_LOG_MAX_PUTS_PER_SECOND" => std::env::var(key).ok(),
        _ => None,
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    let addr = node.addr();
    let shards = knob("OSS_LOAD_SHARDS", 4);
    let r = support::request(
        addr,
        "PUT",
        "/logs",
        Some(format!(r#"{{"settings":{{"number_of_shards":{shards}}}}}"#).as_bytes()),
    );
    assert!((200..300).contains(&r.status), "{} {}", r.status, r.text());
    let start_at = Instant::now();
    let latencies = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for c in 0..clients {
            let latencies = &latencies;
            s.spawn(move || {
                let every = knob("OSS_LOAD_INTERVAL_MS", 0) as u64;
                let began = Instant::now();
                for b in 0..bulks {
                    if every > 0 {
                        let due = std::time::Duration::from_millis(
                            every * (b as u64) + c as u64 * every / clients as u64,
                        );
                        if let Some(wait) = due.checked_sub(began.elapsed()) {
                            std::thread::sleep(wait);
                        }
                    }
                    let mut body = String::new();
                    for d in 0..docs {
                        let n = (c * bulks + b) * docs + d;
                        body.push_str(&format!("{{\"index\":{{\"_id\":\"d{n}\"}}}}\n{}\n", doc(n)));
                    }
                    let at = Instant::now();
                    let r = support::request(addr, "POST", "/logs/_bulk", Some(body.as_bytes()));
                    assert!((200..300).contains(&r.status), "{} {}", r.status, r.text());
                    assert!(
                        r.text().contains("\"errors\":false"),
                        "{}",
                        &r.text()[..200]
                    );
                    latencies.lock().unwrap().push(at.elapsed().as_micros());
                }
            });
        }
    });
    let secs = start_at.elapsed().as_secs_f64();
    let mut l = latencies.into_inner().unwrap();
    l.sort_unstable();
    let rss = std::fs::read_to_string("/proc/self/status")
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with("VmHWM") || l.starts_with("VmRSS"))
        .collect::<Vec<_>>()
        .join(" ");
    println!("{rss}");
    let total = docs * bulks * clients;
    let m = support::request(addr, "GET", "/_prometheus/metrics", None).text();
    let puts: f64 = m
        .lines()
        .filter(|l| l.starts_with("oss_s3_requests_total{op=\"put\""))
        .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
        .sum();
    println!(
        "puts {puts} = {:.1}/s = {:.2} per 1000 docs",
        puts / secs,
        puts * 1000.0 / total as f64
    );
    println!(
        "bulk load: {total} docs in {secs:.2}s = {:.0} docs/s; bulk p50 {} ms p99 {} ms",
        total as f64 / secs,
        l[l.len() / 2] / 1000,
        l[l.len() * 99 / 100] / 1000
    );
}
