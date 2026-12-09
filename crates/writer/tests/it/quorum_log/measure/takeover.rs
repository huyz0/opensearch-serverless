//! Measurement 2 of docs/specs/ebs-quorum-measure: takeover time. A
//! predecessor logs N records over 4 shards and stops; a successor closes
//! its log and replays every shard through the takeover reader. The quorum
//! log after a process crash (the writer's replica reachable), after its
//! zone's loss (both survivors needed), and after a zone's loss with one
//! survivor slow; against the S3 log's fence and replay of the same
//! records. Ignored: run by hand in release, numbers provisional.
//!
//! `cargo test --release -p oss-writer --test it
//! quorum_log::measure::takeover -- --ignored --nocapture`, with
//! `QUORUM_MEASURE_{RECORDS,RTT_US,FILL_WRITERS}` to narrow.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_blob::emulator::faults::Latency;
use oss_blob::{BlobStore, S3Op, StateStore};
use oss_cluster::log_ensemble::Ensembles;
use oss_format::WalRecord;
use oss_writer::log::quorum::{CloseConfig, LogPeer, QuorumConfig};
use oss_writer::log::{NodeLogCommitter, NodeLogTakeover, QuorumSource, TakeoverError};

use super::super::committer::crig;
use super::super::rig::*;
use super::latent::{Latent, Wait};
use super::list;
use crate::common::committer::{rig, shard, window};

/// Shards the predecessor writes, round robin.
const SHARDS: u32 = 4;

/// Records in one minute of measurement 1's 8-writer throughput (about
/// 2,528 acks/s at a 2 ms round trip after the format fix, RESULTS.md).
const MINUTE: u64 = 151_680;

/// Blobs the S3 log writes in a minute on a busy node: one a 100 ms window.
const S3_BLOBS: u64 = 600;

/// S3 latencies, as the spec sets them: PUT 20 ms plus up to 20, GET 10 ms plus up to 5.
pub(super) const PUT: Wait = Wait {
    base: Duration::from_millis(20),
    jitter: Duration::from_millis(20),
};
pub(super) const GET: Wait = Wait {
    base: Duration::from_millis(10),
    jitter: Duration::from_millis(5),
};

/// The ids logged, by shard (index 0 is shard 1).
type Logged = Vec<Vec<String>>;

pub(super) fn record(id: String, seq: i64) -> WalRecord<'static> {
    // About 200 bytes, as measurement 1's small records.
    let pad = "p".repeat(160);
    WalRecord::index(id, format!("{{\"n\":{seq},\"p\":\"{pad}\"}}"), seq, 1, 1)
}

/// `writers` threads commit batches of `batch` records, shard by shard
/// round robin, until `records` are acked; returns the ids by shard and
/// the seconds it took.
fn fill(
    committer: &Arc<NodeLogCommitter>,
    writers: u32,
    records: u64,
    batch: u64,
) -> (Logged, f64) {
    let acked = Arc::new(AtomicU64::new(0));
    let started = Instant::now();
    let threads: Vec<_> = (0..writers)
        .map(|w| {
            let committer = Arc::clone(committer);
            let acked = Arc::clone(&acked);
            std::thread::spawn(move || {
                let mut logged: Logged = vec![Vec::new(); SHARDS as usize];
                let mut seq = 1i64;
                let mut turn = w;
                while acked.load(Ordering::Relaxed) < records {
                    let n = turn % SHARDS;
                    turn = turn.saturating_add(1);
                    let ids: Vec<String> = (0..batch).map(|i| format!("w{w}-{seq}-{i}")).collect();
                    let batch_records: Vec<WalRecord<'static>> =
                        ids.iter().map(|id| record(id.clone(), seq)).collect();
                    committer
                        .commit(&shard(n.saturating_add(1)), 1, &batch_records)
                        .unwrap();
                    logged[n as usize].extend(ids);
                    acked.fetch_add(batch, Ordering::Relaxed);
                    seq = seq.saturating_add(1);
                }
                logged
            })
        })
        .collect();
    let mut all: Logged = vec![Vec::new(); SHARDS as usize];
    for t in threads {
        for (n, ids) in t.join().unwrap().into_iter().enumerate() {
            all[n].extend(ids);
        }
    }
    (all, started.elapsed().as_secs_f64())
}

/// What a take cost.
struct Took {
    close: Duration,
    replay: Duration,
    replayed: u64,
}

/// Closes (fences) `takeover`, then replays every shard, checking the
/// records replayed are the ones logged.
fn take(takeover: &NodeLogTakeover, logged: &Logged) -> Took {
    let at = Instant::now();
    takeover.fence_all().unwrap();
    let close = at.elapsed();
    let at = Instant::now();
    let mut replayed = 0u64;
    for (n, want) in logged.iter().enumerate() {
        let mut got = Vec::with_capacity(want.len());
        takeover
            .for_each_record::<TakeoverError>(&shard((n as u32).saturating_add(1)), |r| {
                got.push(r.id().to_owned());
                Ok(())
            })
            .unwrap();
        // Each take is of one shard and drops what it kept, as a writer's
        // take does.
        takeover.release();
        replayed = replayed.saturating_add(got.len() as u64);
        let mut want = want.clone();
        got.sort();
        want.sort();
        assert_eq!(
            got,
            want,
            "shard {} replayed what was logged",
            n.saturating_add(1)
        );
    }
    Took {
        close,
        replay: at.elapsed(),
        replayed,
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Case {
    Crash,
    ZoneLost,
    ZoneLostSlow,
}

impl Case {
    fn name(self) -> &'static str {
        match self {
            Case::Crash => "quorum crash",
            Case::ZoneLost => "quorum zone lost",
            Case::ZoneLostSlow => "quorum zone lost, slow",
        }
    }
}

/// The quorum log: fill at a jittered `rtt`, stop the writer, then take as
/// `case` says, over a register with S3 latency. With `wire`, the take's
/// peer calls are also encoded as the transport would send them (slower)
/// and their bytes printed.
pub(super) fn quorum(case: Case, rtt: Duration, records: u64, writers: u32, wire: bool) {
    let r = crig(
        QuorumConfig {
            window: Duration::ZERO,
            ack_timeout: QuorumConfig::default().ack_timeout,
            ..config()
        },
        window(100),
    );
    for node in ["w", "a2", "b1", "b2", "c1"] {
        r.rig.link.set(node, Mode::Jittered(rtt));
    }
    let committer = Arc::new(r.committer);
    let batch = (records / MINUTE).max(1);
    let (logged, fill_secs) = fill(&committer, writers, records, batch);
    // The writer process is gone; its replica stays or goes with its zone.
    // Dropping the committer waits for appends in flight, gentler than a
    // crash: the log holds every acked record either way.
    drop(committer);
    let epoch = Ensembles::new(r.rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .ensemble
        .epochs
        .iter()
        .map(|e| e.epoch)
        .max()
        .unwrap();
    let peers: Vec<String> = peers_of(&r.rig, epoch)
        .into_iter()
        .filter(|n| n != "w")
        .collect();
    assert_eq!(peers.len(), 2, "the epoch's two peers");
    match case {
        Case::Crash => {}
        Case::ZoneLost => r.rig.link.set("w", Mode::Down),
        Case::ZoneLostSlow => {
            r.rig.link.set("w", Mode::Down);
            r.rig
                .link
                .set(&peers[0], Mode::Jittered(Duration::from_millis(50)));
        }
    }
    let register = Arc::new(Latent::new(
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        GET,
        PUT,
    ));
    let takeover = NodeLogTakeover::quorum(QuorumSource::new(
        "w",
        Arc::clone(&register) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        CloseConfig {
            seal_timeout: QuorumConfig::default().seal_timeout,
        },
    ));
    let journal = r.rig.link.replica("w").stats().journal_bytes;
    let counted = wire.then(|| {
        let counted = Arc::new(Wire::default());
        *r.rig.link.wire.lock().unwrap() = Some(Arc::clone(&counted));
        counted
    });
    let took = take(&takeover, &logged);
    let (reads, writes) = register.counts();
    let waited = register.waited();
    let peer = takeover.quorum_reads().unwrap_or_default();
    let entries: u64 = takeover.ends().unwrap().values().sum();
    line(
        case.name(),
        &format!("rtt {:.1}ms", rtt.as_secs_f64() * 1e3),
        logged.iter().map(|ids| ids.len() as u64).sum(),
        entries,
        fill_secs,
        &took,
        &format!(
            "register {reads} reads {writes} writes {:.1} ms, peer {} reads {:.1} MB, writer journal {:.1} MB",
            waited.as_secs_f64() * 1e3,
            peer.calls,
            peer.bytes as f64 / 1e6,
            journal as f64 / 1e6
        ),
    );
    if let Some(counted) = counted {
        super::bytes::print_take(case.name(), &counted, journal);
    }
    assert_eq!(r.store.meter().total(), 0, "a quorum run made S3 requests");
}

/// The S3 log: the same records in a minute's blobs, then the successor's
/// fence and replay at S3 latency.
fn s3(records: u64) {
    let r = rig(window(0));
    let per_blob = records.div_ceil(S3_BLOBS);
    let mut logged: Logged = vec![Vec::new(); SHARDS as usize];
    let at = Instant::now();
    for b in 0..S3_BLOBS {
        let n = b.checked_rem(u64::from(SHARDS)).unwrap_or(0) as u32;
        let ids: Vec<String> = (0..per_blob).map(|i| format!("b{b}-{i}")).collect();
        let batch: Vec<WalRecord<'static>> = ids
            .iter()
            .map(|id| record(id.clone(), (b as i64).saturating_add(1)))
            .collect();
        r.committer
            .commit(&shard(n.saturating_add(1)), 1, &batch)
            .unwrap();
        logged[n as usize].extend(ids);
    }
    let fill_secs = at.elapsed().as_secs_f64();
    let wait = |w: Wait| Latency {
        base: w.base,
        jitter: w.jitter,
    };
    r.store.set_latency(S3Op::Put, wait(PUT));
    for op in [S3Op::Get, S3Op::GetRange, S3Op::Head] {
        r.store.set_latency(op, wait(GET));
    }
    let reads = |m: &oss_blob::Meter| {
        [S3Op::Get, S3Op::GetRange, S3Op::Head]
            .into_iter()
            .map(|op| m.count(op))
            .fold(0u64, u64::saturating_add)
    };
    let (puts, gets) = (r.store.meter().count(S3Op::Put), reads(r.store.meter()));
    let takeover = NodeLogTakeover::new(r.log.clone(), r.committer.positions(), "node-2", 2);
    let took = take(&takeover, &logged);
    let entries: u64 = takeover.ends().unwrap().values().sum();
    line(
        "s3 fence",
        "put 20+20ms get 10+5ms",
        per_blob.saturating_mul(S3_BLOBS),
        entries,
        fill_secs,
        &took,
        &format!(
            "S3 {} PUTs {} reads",
            r.store.meter().count(S3Op::Put).saturating_sub(puts),
            reads(r.store.meter()).saturating_sub(gets)
        ),
    );
}

fn line(log: &str, cfg: &str, records: u64, entries: u64, fill: f64, took: &Took, calls: &str) {
    println!(
        "{log:<24} {cfg:<22} records {records:>8} entries {entries:>7} (fill {fill:>5.1} s) close {:>8.1} ms replay {:>8.1} ms total {:>8.1} ms replayed {:>8}  {calls}",
        took.close.as_secs_f64() * 1e3,
        took.replay.as_secs_f64() * 1e3,
        took.close.saturating_add(took.replay).as_secs_f64() * 1e3,
        took.replayed,
    );
}

#[test]
#[ignore = "a measurement, run by hand"]
fn takeover_against_the_s3_fence() {
    // The spec's sizes: a minute of 8-writer throughput and ten times it.
    let sizes = list(
        "QUORUM_MEASURE_RECORDS",
        &[MINUTE, MINUTE.saturating_mul(10)],
    );
    let rtts = list("QUORUM_MEASURE_RTT_US", &[2000u64]);
    let writers = list("QUORUM_MEASURE_FILL_WRITERS", &[8u32])[0];
    for &records in &sizes {
        for &rtt in &rtts {
            let rtt = Duration::from_micros(rtt);
            for case in [Case::Crash, Case::ZoneLost, Case::ZoneLostSlow] {
                quorum(case, rtt, records, writers, false);
            }
        }
        s3(records);
    }
}
