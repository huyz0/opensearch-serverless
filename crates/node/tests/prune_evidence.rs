//! docs/specs/search-shard-pruning AC-12: what pruning costs and saves on a
//! search of an alias of daily indexes with a one-day range, on the emulator
//! with the Java shell's request latency. Ignored: it prints numbers for
//! `VERIFIED.md` and takes minutes. Provisional: an emulator, one process.
//!
//! `cargo test -p oss-node --all-features --release --test prune_evidence -- --ignored --nocapture`
//! Knobs: `PRUNE_EVIDENCE_DAYS` (default 30), `PRUNE_EVIDENCE_DOCS` (docs a
//! day, 500), `PRUNE_EVIDENCE_SEARCHES` (searches after the first, 30).
//!
//! One node writes the days and retires, so every head is left quiet. Then a
//! fresh node searches with pruning off, and another, started after the
//! switch is set, with it on: each search's requests, bytes and latency, the
//! first (every shard cold) apart from the rest.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: sums and means of small test numbers.
#![allow(clippy::arithmetic_side_effects)]

mod suite_rig;

use std::time::{Duration, Instant};

use suite_rig::{Cluster, wait_for};

const DAY_MS: i64 = 86_400_000;
/// 2026-11-01T00:00:00Z.
const FIRST_DAY: i64 = 1_793_491_200_000;

fn knob(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() as f64 - 1.0) * p).round() as usize]
}

/// The process's CPU time so far, ms, from `/proc/self/stat`.
fn cpu_ms() -> f64 {
    use std::io::Read;
    // The line is well under a page.
    let mut buf = [0u8; 4096];
    let len = std::fs::File::open("/proc/self/stat")
        .and_then(|mut file| file.read(&mut buf))
        .unwrap_or(0);
    let stat = String::from_utf8_lossy(&buf[..len]);
    let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let fields: Vec<&str> = after.split_whitespace().collect();
    let ticks = |i: usize| {
        fields
            .get(i)
            .and_then(|f| f.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    // utime and stime are fields 14 and 15 of the line, 12 and 13 here.
    (ticks(11) + ticks(12)) * 10.0
}

fn index_name(day: usize) -> String {
    format!("logs-{:02}", day + 1)
}

fn write_days(cluster: &Cluster, slot: usize, days: usize, docs: usize) {
    for day in 0..days {
        let index = index_name(day);
        let body = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"@timestamp":{"type":"date"},"msg":{"type":"text"}}}}"#;
        let made = cluster.call(slot, "PUT", &format!("/{index}"), Some(body));
        assert_eq!(made.status, 200, "{}", made.text());
        let start = FIRST_DAY + day as i64 * DAY_MS;
        let mut bulk = String::new();
        for d in 0..docs {
            let at = start + (d as i64 * DAY_MS) / docs as i64;
            bulk.push_str(&format!(
                "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{d}\"}}}}\n{{\"@timestamp\":{at},\"msg\":\"event {d} of day {day}\"}}\n"
            ));
        }
        let started = Instant::now();
        loop {
            let r = cluster.call(slot, "POST", "/_bulk?refresh=true", Some(&bulk));
            if r.status == 200 && r.text().contains("\"errors\":false") {
                break;
            }
            assert!(started.elapsed().as_secs() < 60, "bulk: {}", r.text());
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    let actions: Vec<String> = (0..days)
        .map(|d| {
            format!(
                "{{\"add\":{{\"index\":\"{}\",\"alias\":\"logs\"}}}}",
                index_name(d)
            )
        })
        .collect();
    let body = format!("{{\"actions\":[{}]}}", actions.join(","));
    let r = cluster.call(slot, "POST", "/_aliases", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
}

struct Run {
    first: (u64, u64, f64),
    requests: Vec<u64>,
    bytes: Vec<u64>,
    millis: Vec<f64>,
    cpu_ms: f64,
    hits: Vec<String>,
}

fn search_days(cluster: &Cluster, slot: usize, days: usize, searches: usize) -> Run {
    let mut run = Run {
        first: (0, 0, 0.0),
        requests: Vec::new(),
        bytes: Vec::new(),
        millis: Vec::new(),
        cpu_ms: 0.0,
        hits: Vec::new(),
    };
    let cpu = cpu_ms();
    for n in 0..=searches {
        let day = (n * 7) % days;
        let from = FIRST_DAY + day as i64 * DAY_MS;
        let body = format!(
            r#"{{"size":3,"sort":[{{"@timestamp":"asc"}}],"query":{{"range":{{"@timestamp":{{"gte":{from},"lt":{}}}}}}}}}"#,
            from + DAY_MS
        );
        let (requests, bytes) = cluster.sent_total();
        let started = Instant::now();
        let r = cluster.call(slot, "POST", "/logs/_search", Some(&body));
        let millis = started.elapsed().as_secs_f64() * 1e3;
        let (after, after_bytes) = cluster.sent_total();
        let text = r.text();
        assert_eq!(r.status, 200, "{text}");
        let hits = text
            .find("\"hits\":")
            .map_or(String::new(), |at| text[at..].to_owned());
        run.hits.push(hits);
        let one = (after - requests, after_bytes - bytes, millis);
        if n == 0 {
            run.first = one;
        } else {
            run.requests.push(one.0);
            run.bytes.push(one.1);
            run.millis.push(one.2);
        }
        if n == 0 {
            let shards = text
                .find("\"_shards\":")
                .map_or("", |at| &text[at..at + 70]);
            println!("  first search {shards}");
        }
    }
    run.cpu_ms = cpu_ms() - cpu;
    run
}

fn report(label: &str, run: &Run) {
    let mut ms = run.millis.clone();
    ms.sort_by(f64::total_cmp);
    let n = run.requests.len().max(1) as f64;
    println!(
        "{label}: first search {} requests, {} bytes, {:.1} ms; then per search {:.1} requests, {:.0} bytes, p50 {:.1} ms, p99 {:.1} ms; process CPU {:.0} ms over {} searches",
        run.first.0,
        run.first.1,
        run.first.2,
        run.requests.iter().sum::<u64>() as f64 / n,
        run.bytes.iter().sum::<u64>() as f64 / n,
        percentile(&ms, 0.5),
        percentile(&ms, 0.99),
        run.cpu_ms,
        run.requests.len() + 1,
    );
}

#[test]
#[ignore = "evidence: prints numbers and takes minutes"]
fn an_alias_of_daily_indexes_searched_for_one_day_with_pruning_off_and_on() {
    let days = knob("PRUNE_EVIDENCE_DAYS", 30);
    let docs = knob("PRUNE_EVIDENCE_DOCS", 500);
    let searches = knob("PRUNE_EVIDENCE_SEARCHES", 30);
    let mut cluster = Cluster::new(60_000, 1, false).expect("a cluster");
    let writer = cluster.add("w1");
    let written = Instant::now();
    write_days(&cluster, writer, days, docs);
    println!(
        "wrote {days} days of {docs} docs in {:?}",
        written.elapsed()
    );
    cluster.retire(writer);
    let owned = (0..days)
        .filter(|d| cluster.owner_id(&index_name(*d), 0).is_some())
        .count();
    println!("heads naming an owner after the writer retired: {owned}");

    let off = cluster.add("r-off");
    wait_for("the reader answers", 30, || {
        cluster.call(off, "GET", "/_cluster/health", None).status == 200
    });
    let idle = cluster.sent_total().0;
    std::thread::sleep(Duration::from_secs(2));
    println!(
        "background requests in 2 s idle: {}",
        cluster.sent_total().0 - idle
    );
    let off_run = search_days(&cluster, off, days, searches);
    report("pruning off", &off_run);
    let set = cluster.call(
        off,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.search.prune.enabled":true}}"#),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    cluster.kill(off);

    let on = cluster.add("r-on");
    wait_for("the reader answers", 30, || {
        cluster.call(on, "GET", "/_cluster/health", None).status == 200
    });
    let on_run = search_days(&cluster, on, days, searches);
    report("pruning on", &on_run);
    assert_eq!(on_run.hits, off_run.hits, "the same answers either way");
}
