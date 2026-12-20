//! Ack latency and throughput of the quorum committer under load, with
//! peers a round trip away: this file's run against the window floor
//! (docs/specs/ebs-quorum-writer W3), and the shared load driver of
//! docs/specs/ebs-quorum-measure (its runs in submodules). Ignored: run by
//! hand, numbers provisional (sandbox disk, emulated round trip).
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

mod bytes;
mod fsync;
mod latent;
mod recovery;
mod roll;
mod takeover;
mod write;

/// What one load did: every ack's wait, sorted, and the run's length.
pub(super) struct Load {
    pub(super) took: Vec<Duration>,
    pub(super) secs: f64,
    /// Process CPU seconds the run used (user and system).
    pub(super) cpu: f64,
    /// Commits that failed (counted, not timed).
    pub(super) failed: usize,
}

impl Load {
    /// The ack wait at quantile `q`, in milliseconds.
    /// NaN when no commit was acked.
    pub(super) fn ms_at(&self, q: f64) -> f64 {
        let i = ((self.took.len() as f64) * q) as usize;
        self.took
            .get(i.min(self.took.len().saturating_sub(1)))
            .map_or(f64::NAN, |d| d.as_secs_f64() * 1000.0)
    }

    pub(super) fn acks(&self) -> usize {
        self.took.len()
    }
}

/// `writers` threads each committing one record of about `record_bytes`
/// at a time for `secs`, pausing an exponential `think_us` mean between
/// commits.
pub(super) fn drive(
    committer: &Arc<NodeLogCommitter>,
    writers: u32,
    record_bytes: usize,
    think_us: u64,
    secs: u64,
) -> Load {
    let stop = Arc::new(AtomicBool::new(false));
    let cpu_before = cpu_seconds();
    let started = Instant::now();
    let threads: Vec<_> = (1..=writers)
        .map(|w| {
            let committer = Arc::clone(committer);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let pad = "p".repeat(record_bytes.saturating_sub(40));
                let mut took = Vec::new();
                let mut failed = 0usize;
                let mut seq = 1i64;
                while !stop.load(Ordering::Relaxed) {
                    if think_us > 0 {
                        std::thread::sleep(super::rig::jitter_exponential(Duration::from_micros(
                            think_us,
                        )));
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                    let record = oss_format::WalRecord::index(
                        format!("d{seq}"),
                        format!("{{\"n\":{seq},\"p\":\"{pad}\"}}"),
                        seq,
                        1,
                        1,
                    );
                    let at = Instant::now();
                    match committer.commit(&shard(w), 1, &[record]) {
                        Ok(_) => took.push(at.elapsed()),
                        Err(_) => failed = failed.saturating_add(1),
                    }
                    seq = seq.saturating_add(1);
                }
                (took, failed)
            })
        })
        .collect();
    std::thread::sleep(Duration::from_secs(secs));
    stop.store(true, Ordering::Relaxed);
    let mut took: Vec<Duration> = Vec::new();
    let mut failed = 0usize;
    for t in threads {
        let (mine, lost) = t.join().unwrap();
        took.extend(mine);
        failed = failed.saturating_add(lost);
    }
    took.sort();
    Load {
        took,
        secs: started.elapsed().as_secs_f64(),
        cpu: cpu_seconds() - cpu_before,
        failed,
    }
}

/// The process's user and system CPU seconds so far, from
/// `/proc/self/stat` at 100 ticks a second (Linux; 0 elsewhere).
fn cpu_seconds() -> f64 {
    use std::io::Read;
    // One line of /proc/self/stat, at most 1 KiB.
    let mut buf = [0u8; 1024];
    let Ok(n) = std::fs::File::open("/proc/self/stat").and_then(|mut f| f.read(&mut buf)) else {
        return 0.0;
    };
    let Ok(stat) = std::str::from_utf8(&buf[..n.min(buf.len())]) else {
        return 0.0;
    };
    let Some(after) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
        return 0.0;
    };
    let fields: Vec<&str> = after.split_whitespace().collect();
    // utime and stime are fields 14 and 15; `after` starts at field 3.
    let ticks: f64 = fields
        .get(11..13)
        .map(|f| f.iter().filter_map(|v| v.parse::<f64>().ok()).sum())
        .unwrap_or(0.0);
    ticks / 100.0
}

/// A comma-separated list from env `name`, else `default`.
pub(super) fn list<T: std::str::FromStr + Copy>(name: &str, default: &[T]) -> Vec<T> {
    std::env::var(name)
        .ok()
        .map(|s| s.split(',').filter_map(|v| v.trim().parse().ok()).collect())
        .unwrap_or_else(|| default.to_vec())
}

/// Seconds a configuration runs: `QUORUM_MEASURE_SECS`, else 3.
pub(super) fn secs() -> u64 {
    std::env::var("QUORUM_MEASURE_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
}
