//! Ack latency and throughput of the quorum committer under load, with
//! peers a round trip away (docs/specs/ebs-quorum-writer W3). Ignored:
//! run by hand, numbers provisional (sandbox disk, emulated round trip).
//!
//! `QUORUM_MEASURE_WINDOW_US=0,250,500 QUORUM_MEASURE_RTT_US=500,2000
//! [QUORUM_MEASURE_THINK_US=20000] cargo test --release -p oss-writer
//! --test it quorum_log::measure -- --ignored --nocapture`

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use oss_writer::log::NodeLogCommitter;

use super::rig::*;
use crate::common::committer::{Admission, rec, shard, window};
use crate::common::emulated;

/// One run: `writers` threads each committing one small record at a time
/// for `secs`, peers answering after `rtt`; prints acks/s and the ack
/// latency at p50, p99 and the maximum.
fn run(writers: u32, window_us: u64, rtt: Duration, secs: u64) {
    let r = rig(oss_writer::log::quorum::QuorumConfig {
        window: Duration::from_micros(window_us),
        ..config()
    });
    for peer in ["a2", "b1", "b2", "c1"] {
        r.link.set(peer, Mode::Slow(rtt));
    }
    let (_store, node_log) = emulated();
    let committer = Arc::new(NodeLogCommitter::quorum(
        node_log,
        r.log,
        Box::new(Arc::new(Admission::default())),
        // The S3 log's window, which a quorum committer ignores.
        window(100),
    ));
    // With QUORUM_MEASURE_IDLE set, a record finding the log quiet for a
    // whole window goes at once.
    committer.flush_when_idle(std::env::var_os("QUORUM_MEASURE_IDLE").is_some());
    // Opens the epoch before timing.
    committer.commit(&shard(0), 1, &[rec("warm", 1)]).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let threads: Vec<_> = (1..=writers)
        .map(|w| {
            let committer = Arc::clone(&committer);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut took = Vec::new();
                let mut seq = 1;
                // With QUORUM_MEASURE_THINK_US, a random pause (exponential,
                // that mean) between commits, so arrivals are not lined up
                // on window ends.
                let think = think_us();
                let mut x = u64::from(w).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
                while !stop.load(Ordering::Relaxed) {
                    if think > 0 {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        let u = ((x >> 11) as f64 + 1.0) / ((1u64 << 53) as f64 + 1.0);
                        let pause = -(u.ln()) * think as f64;
                        std::thread::sleep(Duration::from_micros(pause as u64));
                    }
                    let started = Instant::now();
                    committer
                        .commit(&shard(w), 1, &[rec(&format!("d{seq}"), seq)])
                        .unwrap();
                    took.push(started.elapsed());
                    seq = seq.saturating_add(1);
                }
                took
            })
        })
        .collect();
    std::thread::sleep(Duration::from_secs(secs));
    stop.store(true, Ordering::Relaxed);
    let mut took: Vec<Duration> = threads
        .into_iter()
        .flat_map(|t| t.join().unwrap())
        .collect();
    took.sort();
    let at = |q: f64| {
        let i = ((took.len() as f64) * q) as usize;
        took[i.min(took.len().saturating_sub(1))].as_secs_f64() * 1000.0
    };
    let stats = committer.quorum_stats().unwrap();
    println!(
        "writers {writers:>3} window {window_us:>4} us rtt {:.1} ms: {:>7.0} acks/s, {:>6.0} windows/s, p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
        rtt.as_secs_f64() * 1000.0,
        took.len() as f64 / secs as f64,
        stats.landed as f64 / secs as f64,
        at(0.5),
        at(0.99),
        at(1.0),
    );
}

#[test]
#[ignore = "a measurement, run by hand"]
fn ack_latency_and_throughput_under_load() {
    let secs = std::env::var("QUORUM_MEASURE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    for rtt in rtts() {
        for window_us in windows() {
            for writers in [1, 8, 64] {
                run(writers, window_us, rtt, secs);
            }
        }
    }
}

/// The round trips measured: `QUORUM_MEASURE_RTT_US`, comma-separated,
/// else 500 µs and 2 ms.
fn rtts() -> Vec<Duration> {
    std::env::var("QUORUM_MEASURE_RTT_US")
        .ok()
        .map(|s| {
            s.split(',')
                .filter_map(|v| v.trim().parse().ok())
                .map(Duration::from_micros)
                .collect()
        })
        .unwrap_or_else(|| vec![Duration::from_micros(500), Duration::from_millis(2)])
}

/// The quorum windows measured: `QUORUM_MEASURE_WINDOW_US`,
/// comma-separated, else 0 and 2000 µs.
fn windows() -> Vec<u64> {
    std::env::var("QUORUM_MEASURE_WINDOW_US")
        .ok()
        .map(|s| s.split(',').filter_map(|v| v.trim().parse().ok()).collect())
        .unwrap_or_else(|| vec![0, 2000])
}

/// The mean pause between a writer's commits: `QUORUM_MEASURE_THINK_US`,
/// else none.
fn think_us() -> u64 {
    std::env::var("QUORUM_MEASURE_THINK_US")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}
