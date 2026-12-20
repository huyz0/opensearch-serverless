//! docs/specs/ebs-merge-copies AC-4: whether a large merge's copy slows
//! other shards' gated publishes, run by hand (`cargo test --release -p
//! oss-node --all-features --test ebs_merge_pace_measure -- --ignored
//! --nocapture`; `MERGE_PACE_REPEAT` repeats, 3 by default).
//!
//! Six nodes in three zones over the S3 emulator with the Java shell's
//! latency profile, as the re-copy rig runs them: a GET's body streamed at
//! 2 MiB/s and holders paced at 8 MiB/s, a sixteenth of the 128 MiB/s
//! default, so the merge is scaled by the same sixteenth: the 90 MiB merged
//! stands for more than the 1 GiB cap. Publishes are gated (`enforce`, writer plus one holder).
//! A one-shard index `big` is filled with 64 MiB in four refreshes under a
//! tier of 64, so nothing merges (the writer's buffer flushes leave about a
//! dozen segments); then an 8-shard index `active` publishes through the
//! gate every 250 ms (one write a shard, then a refresh). After a baseline
//! window, `big`'s own merge policy is lowered to a tier of 4, and its next
//! refresh merges its segments down to about four and publishes that commit
//! through the gate. The cell compares the active publishes' slowest sample
//! (`percentile` 99 of about 30 is the largest) over the merge commit's
//! span with the baseline window's, earlier in the same fleet with the same
//! publisher. Provisional: one sandbox, every node in one process.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// A by-hand measurement: counts, rates and times in plain arithmetic.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod suite_rig;

#[path = "refresh_gate_rig/mod.rs"]
mod probe;

#[allow(dead_code)]
mod recopy_rig;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use probe::{ms, percentile};
use recopy_rig::{answered, doc};
use suite_rig::{Cluster, request, wait_for};

/// A holder's pace, bytes a second (`indices.replication.max_bytes_per_sec`).
const PACE: u64 = 8 << 20;

/// One GET's body rate in the emulator.
const STREAM_RATE: u64 = 2 << 20;

/// Lease lifetime, milliseconds.
const TTL_MS: u64 = 3_000;

/// The nodes and their zones, by slot.
const NODES: [(&str, &str); 6] = [
    ("n1", "az1"),
    ("n2", "az2"),
    ("n3", "az3"),
    ("n4", "az1"),
    ("n5", "az2"),
    ("n6", "az3"),
];

/// The segments `big` is filled with, and each one's bytes.
const SEGMENTS: usize = 4;
const SEGMENT_BYTES: usize = 16 << 20;

/// The active index's shards.
const ACTIVE_SHARDS: usize = 8;

/// How long the baseline window lasts before the merge is asked for.
const BASELINE: Duration = Duration::from_secs(60);

/// Publish samples: when each started and how long it took, if it ended.
type Samples = Arc<Mutex<Vec<(Instant, Option<Duration>)>>>;

fn fleet(dir: &Path) -> Cluster {
    let mut cluster = Cluster::new(TTL_MS, 1, false).expect("the emulator");
    let pace = format!("{PACE}b");
    for (key, value) in [
        ("cluster.routing.allocation.disk.threshold_enabled", "false"),
        ("cluster.routing.allocation.awareness.attributes", "zone"),
        ("serverless.copies.holder.enabled", "true"),
        ("serverless.copies.min", "2"),
        ("serverless.copies.min_zones", "2"),
        ("serverless.copies.publish_gate", "enforce"),
        ("serverless.search.refresh_visibility", "owner"),
        ("indices.replication.max_bytes_per_sec", pace.as_str()),
    ] {
        cluster.put_setting(key, value);
    }
    cluster.set_stream_rate(STREAM_RATE);
    for (id, zone) in NODES {
        let copies = dir.join(id);
        cluster.set("OSS_LOCAL_COPY_DIR", &copies.display().to_string());
        cluster.set("OSS_LOCAL_COPY_BYTES", "4294967296");
        cluster.set("OSS_LOCAL_COPY_MAX_EXTENTS", "100000");
        cluster.set("OSS_NODE_ATTR_ZONE", zone);
        cluster.add(id);
    }
    wait_for("every node sees six", 90, || {
        (0..NODES.len()).all(|s| cluster.nodes_seen(s) == 6)
    });
    cluster
}

/// `big`'s committed segments and their bytes, from `_segments`.
fn segments(cluster: &Cluster) -> Vec<(String, u64)> {
    let r = cluster.call(0, "GET", "/big/_segments", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
    let Some(segments) = v["indices"]["big"]["shards"]["0"][0]["segments"].as_object() else {
        return Vec::new();
    };
    segments
        .iter()
        .map(|(name, s)| (name.clone(), s["size_in_bytes"].as_u64().unwrap_or(0)))
        .collect()
}

/// Fills `big` with `SEGMENTS` segments of about `SEGMENT_BYTES`, each
/// published through the gate.
fn fill(cluster: &Cluster) {
    let create = r#"{"settings":{"number_of_shards":1,"refresh_interval":"-1","index.merge.policy.segments_per_tier":"64","index.merge.policy.max_merge_at_once":"64","index.merge.policy.max_merged_segment":"1gb"}}"#;
    let made = cluster.call(0, "PUT", "/big", Some(create));
    assert_eq!(made.status, 200, "{}", made.text());
    let doc_bytes = 16 << 10;
    let per_bulk = (4 << 20) / doc_bytes;
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut n = 0;
    for _ in 0..SEGMENTS {
        for _ in 0..SEGMENT_BYTES / (per_bulk * doc_bytes) {
            let mut body = String::with_capacity(per_bulk * (doc_bytes + 64));
            for _ in 0..per_bulk {
                body.push_str(&format!(
                    "{{\"index\":{{\"_index\":\"big\",\"_id\":\"{n}\"}}}}\n"
                ));
                body.push_str(&doc(&mut seed, doc_bytes));
                body.push('\n');
                n += 1;
            }
            wait_for("a fill bulk acks", 120, || {
                answered(|| {
                    cluster
                        .call(0, "POST", "/_bulk", Some(&body))
                        .text()
                        .contains("\"errors\":false")
                })
            });
        }
        wait_for("a fill segment publishes past the gate", 600, || {
            answered(|| {
                cluster
                    .call(0, "POST", "/big/_refresh", None)
                    .text()
                    .contains(r#""successful":1"#)
            })
        });
    }
}

/// One active publish through the gate: a write to each shard, then a
/// refresh that publishes them; its time, `None` when refused.
fn publish(addr: std::net::SocketAddr, n: u64) -> Option<Duration> {
    let mut body = String::new();
    for k in 0..ACTIVE_SHARDS as u64 {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"active\",\"_id\":\"{n}-{k}\",\"routing\":\"{k}\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let wrote = request(addr, "POST", "/_bulk", Some(body.as_bytes()));
    if !wrote.text().contains("\"errors\":false") {
        return None;
    }
    let started = Instant::now();
    let refreshed = request(addr, "POST", "/active/_refresh", None);
    let all = format!(r#""successful":{ACTIVE_SHARDS}"#);
    refreshed.text().contains(&all).then(|| started.elapsed())
}

/// What one repeat measured.
struct Figures {
    merged_bytes: u64,
    segments_before: usize,
    segments_after: usize,
    merge_span: Duration,
    merge_refused: u64,
    /// Writes and refreshes of `big` until one merged: 1 when the first
    /// after the cache wait did.
    passes: usize,
    baseline: Vec<Duration>,
    during: Vec<Duration>,
    failed: u64,
}

fn measure(run: usize) -> Figures {
    let dir = oss_testkit::TempDir::new(&format!("ebs-merge-pace-{run}"));
    let cluster = fleet(dir.path());
    fill(&cluster);
    let before = segments(&cluster);
    let create =
        format!(r#"{{"settings":{{"number_of_shards":{ACTIVE_SHARDS},"refresh_interval":"-1"}}}}"#);
    let made = cluster.call(0, "PUT", "/active", Some(&create));
    assert_eq!(made.status, 200, "{}", made.text());
    wait_for("the active shards publish", 60, || {
        publish(cluster.node(0).addr(), 0).is_some()
    });

    let stop = Arc::new(AtomicBool::new(false));
    let samples: Samples = Arc::default();
    let publisher = {
        let (addr, stop, samples) = (cluster.node(0).addr(), stop.clone(), samples.clone());
        std::thread::spawn(move || {
            let mut n = 1;
            while !stop.load(Ordering::SeqCst) {
                let at = Instant::now();
                let took = publish(addr, n);
                samples.lock().expect("samples").push((at, took));
                n += 1;
                std::thread::sleep(Duration::from_millis(250));
            }
        })
    };
    let window = Instant::now();
    std::thread::sleep(BASELINE);
    let baseline_end = Instant::now();
    // The tier the index now asks; the writer's index cache confirms the
    // change after its interval (5 s), so the merge waits until it has.
    let lowered = cluster.call(
        0,
        "PUT",
        "/big/_settings",
        Some(r#"{"index":{"merge":{"policy":{"segments_per_tier":"4","max_merge_at_once":"4"}}}}"#),
    );
    assert_eq!(lowered.status, 200, "{}", lowered.text());
    std::thread::sleep(Duration::from_secs(6));
    let (mut start, mut end) = (Instant::now(), Instant::now());
    let mut after = before.clone();
    let (mut n, mut refused) = (0, 0u64);
    while after.len() >= before.len() && n < 20 {
        let body =
            format!("{{\"index\":{{\"_index\":\"big\",\"_id\":\"t{n}\"}}}}\n{{\"n\":{n}}}\n");
        let w = cluster.call(0, "POST", "/_bulk", Some(&body));
        assert!(w.text().contains("\"errors\":false"), "{}", w.text());
        // A refresh whose commit misses its copies' deadline is refused,
        // and the next one publishes it: the span runs to the first that
        // publishes.
        start = Instant::now();
        let limit = start + Duration::from_secs(180);
        loop {
            let r = cluster.call(0, "POST", "/big/_refresh", None);
            if r.text().contains(r#""successful":1"#) {
                break;
            }
            refused += 1;
            assert!(Instant::now() < limit, "{}", r.text());
            std::thread::sleep(Duration::from_millis(250));
        }
        end = Instant::now();
        after = segments(&cluster);
        n += 1;
    }
    std::thread::sleep(Duration::from_secs(2));
    stop.store(true, Ordering::SeqCst);
    publisher.join().expect("the publisher");
    let samples = samples.lock().expect("samples");
    let pick = |from: Instant, to: Instant| {
        let mut picked: Vec<Duration> = samples
            .iter()
            .filter(|(at, took)| *at >= from && *at <= to && took.is_some())
            .filter_map(|(_, took)| *took)
            .collect();
        picked.sort();
        picked
    };
    let kept: Vec<&String> = before.iter().map(|(name, _)| name).collect();
    Figures {
        merged_bytes: after
            .iter()
            .filter(|(name, _)| !kept.contains(&name))
            .map(|(_, b)| b)
            .sum(),
        segments_before: before.len(),
        segments_after: after.len(),
        merge_span: end - start,
        merge_refused: refused,
        passes: n,
        baseline: pick(window, baseline_end),
        during: pick(start, end),
        failed: samples.iter().filter(|(_, t)| t.is_none()).count() as u64,
    }
}

#[test]
#[ignore = "a measurement, run by hand"]
fn a_large_merges_copy_beside_gated_publishes() {
    let repeat: usize = std::env::var("MERGE_PACE_REPEAT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    println!(
        "pace {} MiB/s a holder, stream {} MiB/s a GET, lease {TTL_MS} ms; provisional",
        PACE >> 20,
        STREAM_RATE >> 20
    );
    println!(
        "| run | big segments before / after | merged MiB | merge commit s (refreshes refused) | passes | baseline p50 / p99 ms (n) | during merge p50 / p99 ms (n) | p99 rise | failed |"
    );
    println!("|---|---|---|---|---|---|---|---|---|");
    let mut rises = Vec::new();
    for run in 0..repeat {
        let f = measure(run);
        let (base, during) = (percentile(&f.baseline, 99), percentile(&f.during, 99));
        let rise = ms(during) / ms(base) - 1.0;
        rises.push(rise);
        println!(
            "| {run} | {} / {} | {:.1} | {:.1} ({}) | {} | {:.0} / {:.0} ({}) | {:.0} / {:.0} ({}) | {:+.1}% | {} |",
            f.segments_before,
            f.segments_after,
            f.merged_bytes as f64 / f64::from(1 << 20),
            f.merge_span.as_secs_f64(),
            f.merge_refused,
            f.passes,
            ms(percentile(&f.baseline, 50)),
            ms(base),
            f.baseline.len(),
            ms(percentile(&f.during, 50)),
            ms(during),
            f.during.len(),
            rise * 100.0,
            f.failed,
        );
    }
    rises.sort_by(f64::total_cmp);
    println!(
        "median p99 rise {:+.1}% (a separate pace for merge copies is built past +5%)",
        rises[rises.len() / 2] * 100.0
    );
}
