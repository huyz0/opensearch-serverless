//! The stall a roll adds (docs/specs/ebs-quorum-roll AC-11): writers
//! commit in a closed loop with peers a jittered round trip away and the
//! register behind S3-like waits; a second in, the epoch's zone-b peer
//! goes down (fails at once) or hangs (answers after 10 s); the committer
//! rolls one `roll_after` later. Prints, a run, the ack waits before the
//! failure, between it and the roll, and around the roll, and the register
//! calls. Ignored: run by hand, numbers provisional.
//!
//! `QUORUM_MEASURE_REPS=5 cargo test --release -p oss-writer --test it
//! quorum_log::measure::roll -- --ignored --nocapture`

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::StateStore;
use oss_writer::log::NodeLogCommitter;
use oss_writer::log::quorum::{LogPeer, QuorumConfig, QuorumLog};

use super::latent::Latent;
use super::takeover::{GET, PUT};
use crate::common::committer::{Admission, rec, shard, window};
use crate::common::emulated;
use crate::quorum_log::rig::*;

const ROLL_AFTER: Duration = Duration::from_secs(1);
const WRITERS: u32 = 8;
const RTT: Duration = Duration::from_millis(2);

/// One ack: when its commit began and how long it waited.
type Ack = (Instant, Duration);

#[derive(Clone, Copy, Debug)]
enum Failure {
    Down,
    Hung,
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// p50, p99 and the maximum of `waits`, in ms; NaN when empty.
fn spread(mut waits: Vec<Duration>) -> (f64, f64, f64) {
    if waits.is_empty() {
        return (f64::NAN, f64::NAN, f64::NAN);
    }
    waits.sort_unstable();
    let at = |q: f64| {
        let i = ((waits.len() as f64 - 1.0) * q).round() as usize;
        ms(waits[i.min(waits.len().saturating_sub(1))])
    };
    (at(0.5), at(0.99), ms(*waits.last().unwrap()))
}

fn run(failure: Failure, rep: u32) {
    let r = rig(config());
    for peer in ["a2", "b1", "b2", "c1"] {
        r.link.set(peer, Mode::Jittered(RTT));
    }
    let register = Arc::new(Latent::new(
        Arc::clone(&r.state) as Arc<dyn StateStore>,
        GET,
        PUT,
    ));
    let log = QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&register) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.fleet))),
        Arc::clone(&r.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.own))),
        QuorumConfig {
            roll_after: ROLL_AFTER,
            ..QuorumConfig::default()
        },
    );
    let (_store, node_log) = emulated();
    let committer = Arc::new(NodeLogCommitter::quorum(
        node_log,
        log,
        Box::new(Arc::new(Admission::default())),
        window(100),
    ));
    committer.commit(&shard(0), 1, &[rec("warm", 1)]).unwrap();
    let acks: Arc<Mutex<Vec<Ack>>> = Arc::default();
    let failed = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let threads: Vec<_> = (1..=WRITERS)
        .map(|w| {
            let (committer, acks, failed, stop) = (
                Arc::clone(&committer),
                Arc::clone(&acks),
                Arc::clone(&failed),
                Arc::clone(&stop),
            );
            std::thread::spawn(move || {
                let mut seq = 1i64;
                let mut mine = Vec::new();
                while !stop.load(Ordering::Relaxed) {
                    let at = Instant::now();
                    match committer.commit(&shard(w), 1, &[rec(&format!("d{seq}"), seq)]) {
                        Ok(_) => mine.push((at, at.elapsed())),
                        Err(_) => {
                            failed.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    seq = seq.saturating_add(1);
                }
                acks.lock().unwrap().extend(mine);
            })
        })
        .collect();
    std::thread::sleep(Duration::from_secs(1));
    let read = oss_cluster::log_ensemble::Ensembles::new(r.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    let epoch = read.ensemble.epochs.last().unwrap().epoch;
    let b = peers_of(&r, epoch)
        .into_iter()
        .find(|p| p.starts_with('b'))
        .unwrap();
    let failed_at = Instant::now();
    r.link.set(
        &b,
        match failure {
            Failure::Down => Mode::Down,
            Failure::Hung => Mode::Slow(Duration::from_secs(10)),
        },
    );
    let calls = register.counts();
    let end = failed_at.checked_add(ROLL_AFTER.saturating_mul(3)).unwrap();
    let mut rolled_at = None;
    while Instant::now() < end {
        if rolled_at.is_none() && committer.quorum_stats().unwrap().rolled > 0 {
            rolled_at = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    stop.store(true, Ordering::Relaxed);
    for t in threads {
        t.join().unwrap();
    }
    let after = register.counts();
    let stats = committer.quorum_stats().unwrap();
    let acks = acks.lock().unwrap().clone();
    let Some(rolled_at) = rolled_at else {
        println!("{failure:?} rep {rep}: no roll ({stats:?})");
        return;
    };
    // Around the roll: acks whose commit began within 50 ms before the
    // roll was seen or ended after it.
    let window_start = rolled_at.checked_sub(Duration::from_millis(50)).unwrap();
    let before: Vec<_> = acks
        .iter()
        .filter(|(at, _)| *at < failed_at)
        .map(|a| a.1)
        .collect();
    let two_copies: Vec<_> = acks
        .iter()
        .filter(|(at, took)| *at >= failed_at && at.checked_add(*took).unwrap() < window_start)
        .map(|a| a.1)
        .collect();
    let around: Vec<_> = acks
        .iter()
        .filter(|(at, took)| {
            at.checked_add(*took).unwrap() >= window_start
                && *at <= rolled_at.checked_add(Duration::from_millis(50)).unwrap()
        })
        .map(|a| a.1)
        .collect();
    let (b50, b99, bmax) = spread(before);
    let (t50, t99, tmax) = spread(two_copies);
    let (r50, r99, rmax) = spread(around.clone());
    println!(
        "{failure:?} rep {rep}: rolled {:.0} ms after the failure; before p50 {b50:.1} p99 {b99:.1} max {bmax:.1}; two copies p50 {t50:.1} p99 {t99:.1} max {tmax:.1}; around the roll n {} p50 {r50:.1} p99 {r99:.1} max {rmax:.1} ms; failed commits {}; register reads {} writes {} after the failure; rolled {} ended {}",
        ms(rolled_at.saturating_duration_since(failed_at)),
        around.len(),
        failed.load(Ordering::Relaxed),
        after.0.saturating_sub(calls.0),
        after.1.saturating_sub(calls.1),
        stats.rolled,
        stats.ended,
    );
}

#[test]
#[ignore = "measurement: run by hand in release"]
fn roll_stall() {
    let reps: u32 = std::env::var("QUORUM_MEASURE_REPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3);
    println!(
        "roll stall: {WRITERS} closed-loop writers, rtt {RTT:?} jittered, register GET 10+5 ms PUT 20+20 ms, roll_after {ROLL_AFTER:?}, ack_timeout 2 s"
    );
    for failure in [Failure::Down, Failure::Hung] {
        for rep in 1..=reps {
            run(failure, rep);
        }
    }
}
