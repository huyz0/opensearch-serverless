//! Measurement 1 of docs/specs/ebs-quorum-measure: write latency and
//! throughput, the quorum log against the S3 log, with one slow peer, and
//! the floor an `async` ack could reach. Ignored: run by hand in release,
//! numbers provisional (sandbox disk, emulated round trips and S3).
//!
//! `cargo test --release -p oss-writer --test it
//! quorum_log::measure::write -- --ignored --nocapture`, with
//! `QUORUM_MEASURE_{SECS,RTT_US,WRITERS,RECORD_BYTES,THINK_US}` to narrow.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use oss_blob::emulator::faults::Latency;
use oss_blob::{BlobStore, S3Op};
use oss_writer::log::NodeLogCommitter;

use super::super::rig::*;
use super::{Load, drive, list, secs};
use crate::common::committer::{Admission, rec, rig_on, shard, window};
use crate::common::emulated;

/// S3 PUT latency: 20 ms plus up to 20 ms, and a tail case of up to 80 ms.
const PUTS: [(u64, u64); 2] = [(20, 20), (20, 80)];

/// One configuration's line.
fn line(log: &str, cfg: &str, load: &Load, record_bytes: usize, requests: (&str, u64)) {
    let acks = load.acks() as f64;
    println!(
        "{log:<14} {cfg:<34} n {:>6} {:>8.0} acks/s {:>7.2} MB/s p50 {:>7.2} p99 {:>7.2} max {:>7.2} ms  {} {:>7.1}/1k acks  cpu {:.3} s/1k acks  failed {}",
        load.acks(),
        acks / load.secs,
        acks * record_bytes as f64 / load.secs / 1e6,
        load.ms_at(0.5),
        load.ms_at(0.99),
        load.ms_at(1.0),
        requests.0,
        requests.1 as f64 * 1000.0 / acks.max(1.0),
        load.cpu * 1000.0 / acks.max(1.0),
        load.failed,
    );
}

/// The quorum log at window 0 and the production ack timeout, peers a
/// jittered `rtt` away (one of the epoch's two peers `slow` instead, when
/// given); asserts no S3 request.
fn quorum(rtt: Duration, slow: Option<Duration>, cfg: (u32, usize, u64)) -> (Load, u64) {
    let (writers, record_bytes, think) = cfg;
    let r = rig(oss_writer::log::quorum::QuorumConfig {
        window: Duration::ZERO,
        ack_timeout: oss_writer::log::quorum::QuorumConfig::default().ack_timeout,
        ..config()
    });
    for peer in ["a2", "b1", "b2", "c1"] {
        r.link.set(peer, Mode::Jittered(rtt));
    }
    let (store, node_log) = emulated();
    let link = Arc::clone(&r.link);
    let committer = Arc::new(NodeLogCommitter::quorum(
        node_log,
        r.log,
        Box::new(Arc::new(Admission::default())),
        window(100),
    ));
    committer.commit(&shard(0), 1, &[rec("warm", 1)]).unwrap();
    if let Some(slow) = slow {
        // The warm commit ran only to the epoch's peers (both, or the one
        // that answered first); the first by name goes slow.
        let mut peers: Vec<String> = link.runs_to.lock().unwrap().keys().cloned().collect();
        peers.sort();
        if let Some(peer) = peers.first() {
            link.set(peer, Mode::Jittered(slow));
        }
    }
    let runs_before = link.runs.load(Ordering::Relaxed);
    let load = drive(&committer, writers, record_bytes, think, secs());
    assert_eq!(store.meter().total(), 0, "a quorum run made S3 requests");
    (
        load,
        link.runs
            .load(Ordering::Relaxed)
            .saturating_sub(runs_before),
    )
}

/// The S3 log at its 100 ms window (the smallest the setting allows), PUTs
/// `base` ms plus up to `jitter` ms.
fn s3(put: (u64, u64), cfg: (u32, usize, u64)) -> (Load, u64) {
    let (writers, record_bytes, think) = cfg;
    let (store, log) = emulated();
    store.set_latency(
        S3Op::Put,
        Latency {
            base: Duration::from_millis(put.0),
            jitter: Duration::from_millis(put.1),
        },
    );
    let r = rig_on(Arc::clone(&store), log, window(100));
    r.committer.commit(&shard(0), 1, &[rec("warm", 1)]).unwrap();
    let before = store.meter().count(S3Op::Put);
    let load = drive(&r.committer, writers, record_bytes, think, secs());
    (load, store.meter().count(S3Op::Put).saturating_sub(before))
}

#[test]
#[ignore = "a measurement, run by hand"]
fn write_against_the_s3_log() {
    let rtts = list("QUORUM_MEASURE_RTT_US", &[500u64, 2000]);
    let writers = list("QUORUM_MEASURE_WRITERS", &[1u32, 8, 64]);
    let sizes = list("QUORUM_MEASURE_RECORD_BYTES", &[200usize, 16384]);
    let thinks = list("QUORUM_MEASURE_THINK_US", &[0u64, 20_000]);
    for &w in &writers {
        for &size in &sizes {
            for &think in &thinks {
                let cfg = (w, size, think);
                let name = |extra: &str| format!("w{w} {size}B think {think}us {extra}");
                for &rtt in &rtts {
                    let rtt = Duration::from_micros(rtt);
                    let label = format!("rtt {:.1}ms", rtt.as_secs_f64() * 1e3);
                    let (load, runs) = quorum(rtt, None, cfg);
                    line("quorum", &name(&label), &load, size, ("runs", runs));
                    let slow = Some(Duration::from_millis(50));
                    let (load, runs) = quorum(rtt, slow, cfg);
                    line("quorum slow", &name(&label), &load, size, ("runs", runs));
                }
                // The ack's floor with no peer wait: the own copy's append
                // and fsync. A faithful `async` would not wait for the fsync
                // either, so its ack is below this (a bound, not built).
                let (load, runs) = quorum(Duration::ZERO, None, cfg);
                line("async bound", &name("rtt 0"), &load, size, ("runs", runs));
                for put in PUTS {
                    let label = format!("put {}+{}ms", put.0, put.1);
                    let (load, puts) = s3(put, cfg);
                    line("s3 log", &name(&label), &load, size, ("PUTs", puts));
                }
            }
        }
    }
}
