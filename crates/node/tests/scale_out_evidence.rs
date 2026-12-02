//! What a fleet under load sees when a node joins: three nodes write and
//! search a set of indexes, a fourth joins, and the run reports how soon the
//! joiner serves a search, how its first searches compare with a warm node's,
//! where the shards' writes go (placement owner against the head's holder),
//! the write and search latency before and after, failed requests and the
//! store requests of each phase. Over the emulator with the Java test kit's
//! latency. Evidence run by hand with `--ignored --nocapture`; a percentile is
//! not a predicate.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test arithmetic on counts and durations; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

mod suite_rig;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::S3Op;
use oss_cluster::placement::{ShardKey, owner};
use suite_rig::{Cluster, request, wait_for};

const TTL_MS: u64 = 3_000;
const SHARDS: u32 = 6;

fn env(key: &str, default: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

fn bulk_body(index: &str, ids: std::ops::Range<u64>) -> String {
    let mut body = String::new();
    for id in ids {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id},\"t\":\"word{}\"}}\n",
            id % 17
        ));
    }
    body
}

fn requests(cluster: &Cluster) -> [u64; 4] {
    [
        cluster.sent(S3Op::Get) + cluster.sent(S3Op::GetRange) + cluster.sent(S3Op::Head),
        cluster.sent(S3Op::Put),
        cluster.sent(S3Op::List),
        cluster.sent(S3Op::Delete),
    ]
}

fn minus(a: [u64; 4], b: [u64; 4]) -> [u64; 4] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]]
}

/// One request's record: when it started (since the run began), how long it
/// took, which slot served it and whether it succeeded.
#[derive(Clone, Copy)]
struct Sample {
    at: Duration,
    took: Duration,
    slot: usize,
    ok: bool,
}

fn pct(mut v: Vec<Duration>, p: f64) -> Duration {
    if v.is_empty() {
        return Duration::ZERO;
    }
    v.sort();
    v[((v.len() as f64 - 1.0) * p).round() as usize]
}

fn summary(label: &str, samples: &[Sample], keep: impl Fn(&Sample) -> bool) {
    let kept: Vec<&Sample> = samples.iter().filter(|s| keep(s)).collect();
    let ok: Vec<Duration> = kept.iter().filter(|s| s.ok).map(|s| s.took).collect();
    let failed = kept.iter().filter(|s| !s.ok).count();
    eprintln!(
        "RESULT {label}: n={} failed={failed} p50={:?} p90={:?} p99={:?} max={:?}",
        kept.len(),
        pct(ok.clone(), 0.5),
        pct(ok.clone(), 0.9),
        pct(ok.clone(), 0.99),
        pct(ok, 1.0),
    );
}

/// Shards whose placement owner over `ids` is not the node the head names.
fn misplaced(cluster: &Cluster, indexes: &[String], ids: &[&str]) -> (usize, usize) {
    let mut off = 0;
    let mut owned = 0;
    for name in indexes {
        for shard in 0..SHARDS {
            let Some(holder) = cluster.owner_id(name, shard) else {
                continue;
            };
            owned += 1;
            let key = ShardKey::new(name, shard as i32);
            let placed = owner(key, ids.iter().copied()).expect("an owner");
            off += usize::from(placed != holder);
        }
    }
    (off, owned)
}

#[test]
#[ignore = "evidence: run by hand with --nocapture"]
fn a_fleet_under_load_gains_a_node() {
    let divisor = env("EVIDENCE_DIVISOR", 1) as u32;
    let index_count = env("EVIDENCE_INDEXES", 8);
    let steady = Duration::from_secs(env("EVIDENCE_STEADY_SECS", 10));
    let after = Duration::from_secs(env("EVIDENCE_AFTER_SECS", 30));
    let mut cluster = Cluster::new(TTL_MS, divisor, false).expect("emulated");
    for (key, value) in std::env::vars() {
        if let Some(k) = key.strip_prefix("EVIDENCE_SET_") {
            cluster.set(k, &value);
        }
    }
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    wait_for("all see three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    let indexes: Vec<String> = (0..index_count).map(|i| format!("ix{i}")).collect();
    for (i, name) in indexes.iter().enumerate() {
        let body = format!("{{\"settings\":{{\"index\":{{\"number_of_shards\":{SHARDS}}}}}}}");
        let made = cluster.call(i % 3, "PUT", &format!("/{name}"), Some(&body));
        assert_eq!(made.status, 200, "{}", made.text());
        let r = cluster.call(
            i % 3,
            "POST",
            "/_bulk?refresh=true",
            Some(&bulk_body(name, 0..60)),
        );
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let (off, owned) = misplaced(&cluster, &indexes, &["n1", "n2", "n3"]);
    eprintln!("RESULT before join: misplaced={off}/{owned}");

    // The slots a client sends to; the joiner is added once it is started.
    let addrs: Arc<Mutex<Vec<SocketAddr>>> =
        Arc::new(Mutex::new((0..3).map(|s| cluster.node(s).addr()).collect()));
    let stop = Arc::new(AtomicBool::new(false));
    let began = Instant::now();
    let writes = Arc::new(Mutex::new(Vec::<Sample>::new()));
    let searches = Arc::new(Mutex::new(Vec::<Sample>::new()));
    let next_id = Arc::new(AtomicUsize::new(1_000));
    let mut workers = Vec::new();
    for w in 0..env("EVIDENCE_WRITERS", 2) {
        let (addrs, stop, writes, next_id, indexes) = (
            Arc::clone(&addrs),
            Arc::clone(&stop),
            Arc::clone(&writes),
            Arc::clone(&next_id),
            indexes.clone(),
        );
        workers.push(std::thread::spawn(move || {
            let mut turn = w as usize;
            while !stop.load(Ordering::Relaxed) {
                let list = addrs.lock().expect("addrs").clone();
                let slot = turn % list.len();
                let name = &indexes[turn % indexes.len()];
                let first = next_id.fetch_add(30, Ordering::Relaxed) as u64;
                let body = bulk_body(name, first..first + 30);
                let at = began.elapsed();
                let started = Instant::now();
                let r = request(list[slot], "POST", "/_bulk", Some(body.as_bytes()));
                let ok = r.status == 200 && r.text().contains("\"errors\":false");
                if !ok {
                    let t = r.text();
                    let at = t.find("\"error\"").unwrap_or(0);
                    eprintln!(
                        "write failed on {slot}: {} {}",
                        r.status,
                        &t[at..t.len().min(at + 500)]
                    );
                }
                writes.lock().expect("writes").push(Sample {
                    at,
                    took: started.elapsed(),
                    slot,
                    ok,
                });
                turn += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
        }));
    }
    for w in 0..env("EVIDENCE_SEARCHERS", 2) {
        let (addrs, stop, searches, indexes) = (
            Arc::clone(&addrs),
            Arc::clone(&stop),
            Arc::clone(&searches),
            indexes.clone(),
        );
        workers.push(std::thread::spawn(move || {
            let mut turn = w as usize;
            while !stop.load(Ordering::Relaxed) {
                let list = addrs.lock().expect("addrs").clone();
                // The joiner, once listed, is sent every fourth search, as
                // a balancer gives each of four nodes a quarter.
                let slot = turn % list.len();
                let name = &indexes[(turn / list.len()) % indexes.len()];
                let at = began.elapsed();
                let started = Instant::now();
                let r = request(
                    list[slot],
                    "POST",
                    &format!("/{name}/_search"),
                    Some(br#"{"query":{"match":{"t":"word3"}},"size":10}"#),
                );
                let ok = r.status == 200 && r.text().contains(&format!("\"successful\":{SHARDS}"));
                if !ok {
                    let t = r.text();
                    let at = t.find("\"failures\"").unwrap_or(0);
                    eprintln!(
                        "search failed on {slot}: {} {}",
                        r.status,
                        &t[at..t.len().min(at + 700)]
                    );
                }
                searches.lock().expect("searches").push(Sample {
                    at,
                    took: started.elapsed(),
                    slot,
                    ok,
                });
                turn += 1;
                std::thread::sleep(Duration::from_millis(10));
            }
        }));
    }
    std::thread::sleep(steady);
    let before_join = requests(&cluster);
    let joined_at = began.elapsed();
    let join_started = Instant::now();
    let slot = cluster.add("n4");
    let started_in = join_started.elapsed();
    wait_for("all see four", 30, || {
        (0..4).all(|s| cluster.nodes_seen(s) == 4)
    });
    let seen_in = join_started.elapsed();
    // A balancer adds the joiner once it is started and seen.
    addrs.lock().expect("addrs").push(cluster.node(slot).addr());
    let mut held_trace = Vec::new();
    let end = Instant::now() + after;
    while Instant::now() < end {
        std::thread::sleep(Duration::from_secs(2));
        held_trace.push((
            join_started.elapsed().as_secs(),
            (0..4).map(|s| cluster.held_of(s)).collect::<Vec<_>>(),
        ));
    }
    stop.store(true, Ordering::Relaxed);
    for w in workers {
        w.join().expect("worker");
    }
    let spent_after = minus(requests(&cluster), before_join);
    let writes = writes.lock().expect("writes").clone();
    let searches = searches.lock().expect("searches").clone();
    eprintln!("RESULT joiner started in {started_in:?}, seen by all in {seen_in:?}");
    let first = searches
        .iter()
        .filter(|s| s.slot == 3 && s.ok)
        .map(|s| s.at)
        .min();
    eprintln!(
        "RESULT joiner first served search {:?} after join",
        first.map(|f| f - joined_at)
    );
    let joiner: Vec<&Sample> = searches.iter().filter(|s| s.slot == 3).collect();
    eprintln!(
        "RESULT joiner first 10 searches: {:?}",
        joiner.iter().take(10).map(|s| s.took).collect::<Vec<_>>()
    );
    summary("search before join (old nodes)", &searches, |s| {
        s.at < joined_at
    });
    summary("search after join (old nodes)", &searches, |s| {
        s.at >= joined_at && s.slot < 3
    });
    summary("search after join (joiner, all)", &searches, |s| {
        s.slot == 3
    });
    summary("search after join (joiner, past first 10)", &searches, {
        let tenth = joiner.get(9).map_or(Duration::MAX, |s| s.at);
        move |s| s.slot == 3 && s.at > tenth
    });
    summary("write before join", &writes, |s| s.at < joined_at);
    summary("write after join (entry old)", &writes, |s| {
        s.at >= joined_at && s.slot < 3
    });
    summary("write after join (entry joiner)", &writes, |s| s.slot == 3);
    summary("write last 10 s", &writes, |s| {
        s.at + Duration::from_secs(10) >= joined_at + after
    });
    let (off, owned) = misplaced(&cluster, &indexes, &["n1", "n2", "n3", "n4"]);
    eprintln!("RESULT after join: misplaced={off}/{owned}");
    eprintln!("RESULT held trace (secs since join, held per node): {held_trace:?}");
    eprintln!(
        "RESULT store requests after join [get+head, put, list, delete]: {spent_after:?} over {after:?}"
    );
}

/// The store requests a hand-back costs a shard: three nodes, one write to
/// every shard, a fourth node joins, every shard is written once more and
/// the fleet is left for three lease lifetimes; the run reports the
/// requests from the join on and the shards the joiner took. Run with
/// `EVIDENCE_SET_OSS_HAND_BACK` true and false; the difference over the
/// shards moved is a move's cost.
#[test]
#[ignore = "evidence: run by hand with --nocapture"]
fn the_requests_of_a_hand_back() {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    for (key, value) in std::env::vars() {
        if let Some(k) = key.strip_prefix("EVIDENCE_SET_") {
            cluster.set(k, &value);
        }
    }
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    wait_for("all see three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    let indexes: Vec<String> = (0..8).map(|i| format!("ix{i}")).collect();
    let write_all = |cluster: &Cluster, round: u64| {
        for (i, name) in indexes.iter().enumerate() {
            let r = cluster.call(
                i % 3,
                "POST",
                "/_bulk",
                Some(&bulk_body(name, round * 60..round * 60 + 60)),
            );
            assert!(r.text().contains("\"errors\":false"), "{}", r.text());
        }
    };
    for name in &indexes {
        let body = format!("{{\"settings\":{{\"index\":{{\"number_of_shards\":{SHARDS}}}}}}}");
        assert_eq!(
            cluster
                .call(0, "PUT", &format!("/{name}"), Some(&body))
                .status,
            200
        );
    }
    write_all(&cluster, 0);
    std::thread::sleep(Duration::from_millis(TTL_MS * 2));
    let before = requests(&cluster);
    let slot = cluster.add("n4");
    wait_for("all see four", 30, || {
        (0..4).all(|s| cluster.nodes_seen(s) == 4)
    });
    write_all(&cluster, 1);
    std::thread::sleep(Duration::from_millis(TTL_MS * 3));
    write_all(&cluster, 2);
    let spent = minus(requests(&cluster), before);
    let (off, owned) = misplaced(&cluster, &indexes, &["n1", "n2", "n3", "n4"]);
    eprintln!(
        "RESULT requests from the join [get+head, put, list, delete]: {spent:?}; joiner holds {}; misplaced {off}/{owned}",
        cluster.held_of(slot)
    );
}
