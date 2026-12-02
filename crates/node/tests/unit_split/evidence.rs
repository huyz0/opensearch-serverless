//! docs/specs/unit-split-trigger, "Default": what a split costs the writes
//! running through it, on the emulator with the Java's request latency.
//! Ignored: it prints numbers for `VERIFIED.md` and takes minutes.
//!
//! `cargo test -p oss-node --all-features --test unit_split -- --ignored --nocapture`
//! Knobs: `SPLIT_EVIDENCE_RUNS` (default 3), `SPLIT_EVIDENCE_SECONDS`
//! (default 20).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use oss_blob::S3Op;

use super::suite_rig::{Cluster, wait_for};
use super::{allow_splits, bulk, create, gets};

fn knob(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// The `q`th quantile of `sorted`, in milliseconds.
fn quantile(sorted: &[Duration], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let at = ((sorted.len() as f64 - 1.0) * q).round() as usize;
    sorted[at.min(sorted.len() - 1)].as_secs_f64() * 1_000.0
}

/// One run: two writers for `seconds`, and a split of unit 0 at half time
/// when `split`. Gives the bulks' latencies, sorted, and the requests sent.
fn run(split: bool, seconds: u64) -> (Vec<Duration>, u64, u64) {
    let mut cluster = Cluster::new(3_000, 1, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    create(&cluster, 0, "ev");
    allow_splits(&cluster, 0);
    assert!(bulk(&cluster, 0, "ev", 0..2_000), "the first writes");
    let _ = cluster.call(0, "POST", "/ev/_refresh", None);
    let before = (gets(&cluster), cluster.sent(S3Op::Put));
    let took = Mutex::new(Vec::new());
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        for w in 0..2u32 {
            let (took, stop, cluster) = (&took, &stop, &cluster);
            s.spawn(move || {
                let mut at = 10_000 + w * 1_000_000;
                while !stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    assert!(bulk(cluster, 0, "ev", at..at + 10), "a bulk refused");
                    took.lock().expect("took").push(started.elapsed());
                    at += 10;
                }
            });
        }
        std::thread::sleep(Duration::from_secs(seconds / 2));
        let answer = split.then(|| cluster.call(0, "POST", "/_serverless/split/ev/0", None));
        std::thread::sleep(Duration::from_secs(seconds / 2));
        // Stopped before any assert, so a failed split does not hang the scope.
        stop.store(true, Ordering::Relaxed);
        if let Some(answer) = answer {
            assert_eq!(answer.status, 200, "{}", answer.text());
        }
    });
    let mut took = took.into_inner().expect("took");
    took.sort();
    (
        took,
        gets(&cluster) - before.0,
        cluster.sent(S3Op::Put) - before.1,
    )
}

#[test]
#[ignore = "evidence: prints numbers, takes minutes"]
fn writes_through_a_split_against_writes_with_none() {
    let runs = knob("SPLIT_EVIDENCE_RUNS", 3);
    let seconds = knob("SPLIT_EVIDENCE_SECONDS", 20);
    for split in [false, true] {
        for n in 0..runs {
            let (took, gets, puts) = run(split, seconds);
            println!(
                "split={split} run={n} bulks={} p50={:.1}ms p99={:.1}ms max={:.1}ms gets={gets} puts={puts}",
                took.len(),
                quantile(&took, 0.50),
                quantile(&took, 0.99),
                quantile(&took, 1.0),
            );
        }
    }
}
