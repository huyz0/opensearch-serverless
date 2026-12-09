//! Measurement 3 of docs/specs/ebs-quorum-measure: recovery bytes. The
//! writer's zone is lost while one surviving peer lags the other by `K`
//! entries (that peer was down while the writer logged them), and a
//! successor closes the epoch. Three figures from one close: what it
//! recovered as built (each lagging replica from its own last entry to
//! `L`), the entries in (LAC, `L`] that ADR 0901 bounds recovery by, and
//! the entries from the trim point to `L` (no bound). Ignored: run by
//! hand in release, numbers provisional.
//!
//! `cargo test --release -p oss-writer --test it
//! quorum_log::measure::recovery -- --ignored --nocapture`, with
//! `QUORUM_MEASURE_{LAGS,BASE,RTT_US}` to narrow.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, StateStore};
use oss_cluster::log_ensemble::Ensembles;
use oss_quorum_log::{ReadEnd, ReadRange};
use oss_writer::log::quorum::{CloseConfig, LogPeer, QuorumConfig, close_epoch};

use super::super::committer::crig;
use super::super::rig::*;
use super::latent::Latent;
use super::list;
use super::takeover::{GET, PUT, record};
use crate::common::committer::{shard, window};

/// Entries and their bytes.
#[derive(Clone, Copy, Default)]
struct Span {
    entries: u64,
    bytes: u64,
}

/// The last entry `node` holds of `epoch` contiguously, read live
/// (headers only) on from `after` (an entry it is known to hold), or from
/// 0; `None` when it holds none.
fn last_of(r: &Rig, node: &str, epoch: u64, after: Option<u64>) -> Option<u64> {
    let replica = r.link.replica(node);
    let mut out = Vec::new();
    let mut from = after.unwrap_or(0);
    let mut last = after;
    loop {
        let read = replica
            .read_live(
                &ReadRange {
                    writer: "w",
                    epoch,
                    from,
                    to: u64::MAX >> 1,
                    max_bytes: 1 << 20,
                    headers: true,
                },
                &mut out,
            )
            .unwrap();
        if let Some((n, _)) = read.entries.last() {
            last = Some(*n);
        }
        match read.end {
            ReadEnd::More(next) => from = next,
            ReadEnd::Done | ReadEnd::Lacks(_) => return last,
        }
    }
}

/// The entries `node` holds of the sealed `epoch` from `from` to `to`,
/// with their bytes.
fn span(r: &Rig, node: &str, epoch: u64, from: u64, to: u64) -> Span {
    let replica = r.link.replica(node);
    let mut out = Vec::new();
    let mut at = from;
    let mut got = Span::default();
    while at <= to {
        let read = replica
            .read(
                &ReadRange {
                    writer: "w",
                    epoch,
                    from: at,
                    to,
                    max_bytes: 1 << 20,
                    headers: false,
                },
                &mut out,
            )
            .unwrap();
        for (_, range) in &read.entries {
            got.entries = got.entries.saturating_add(1);
            got.bytes = got.bytes.saturating_add(range.len() as u64);
        }
        match read.end {
            ReadEnd::More(next) => at = next,
            ReadEnd::Done => break,
            ReadEnd::Lacks(n) => panic!("{node} lacks entry {n} of a sealed epoch"),
        }
    }
    got
}

/// One writer commits one record at a time to 4 shards until `until`
/// says stop; `seq` numbers the records.
fn commit_until(
    committer: &oss_writer::log::NodeLogCommitter,
    seq: &mut i64,
    mut until: impl FnMut() -> bool,
) {
    let started = Instant::now();
    while !until() {
        assert!(
            started.elapsed() < Duration::from_secs(120),
            "the log did not reach the entry wanted"
        );
        let n = u32::try_from(seq.rem_euclid(4)).unwrap_or(0);
        committer
            .commit(
                &shard(n.saturating_add(1)),
                1,
                &[record(format!("d{seq}"), *seq)],
            )
            .unwrap();
        *seq = seq.saturating_add(1);
    }
}

/// One close: `base` entries on both peers, then `lag` more while the
/// second is down, then the writer's zone is lost and the second comes
/// back for the close. With `wire`, the close's peer calls are also
/// encoded as the transport would send them and their bytes printed.
pub(super) fn run(lag: u64, base: u64, rtt: Duration, wire: bool) {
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
    let mut seq = 1i64;
    // Opens the epoch.
    let mut opened = false;
    commit_until(&r.committer, &mut seq, || {
        std::mem::replace(&mut opened, true)
    });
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
    let (ahead, behind) = (peers[0].as_str(), peers[1].as_str());
    // Every entry acked is on the writer and a peer; the other peer gets
    // each run too but may answer later, and a peer behind catches up
    // only with the next append. Wait a while for both to hold the same,
    // committing one more record when they do not.
    let (mut a, mut b) = (None, None);
    commit_until(&r.committer, &mut seq, || {
        a = last_of(&r.rig, ahead, epoch, a);
        a.is_some_and(|l| l >= base)
    });
    let started = Instant::now();
    let settled = 'settled: loop {
        for _ in 0..20 {
            a = last_of(&r.rig, ahead, epoch, a);
            b = last_of(&r.rig, behind, epoch, b);
            if let Some(held) = a.filter(|_| a == b) {
                break 'settled held;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "peers did not settle"
        );
        let mut once = false;
        commit_until(&r.committer, &mut seq, || {
            std::mem::replace(&mut once, true)
        });
    };
    // With `behind` down every ack rests on `ahead`, so it holds each
    // entry acked; one record a commit is one entry.
    r.rig.link.set(behind, Mode::Down);
    let target = settled.saturating_add(lag);
    commit_until(&r.committer, &mut seq, || {
        a = last_of(&r.rig, ahead, epoch, a);
        a.is_some_and(|l| l >= target)
    });
    drop(r.committer);
    let last = last_of(&r.rig, ahead, epoch, None).unwrap();
    assert_eq!(last, target, "one entry a commit");
    assert_eq!(last_of(&r.rig, behind, epoch, None), Some(settled));
    // The writer's zone is lost; the lagging peer is back.
    r.rig.link.set("w", Mode::Down);
    r.rig.link.set(behind, Mode::Jittered(rtt));
    let register = Arc::new(Latent::new(
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        GET,
        PUT,
    ));
    let ensembles = Ensembles::new(register.as_ref(), "t/", "w").unwrap();
    let link = Arc::clone(&r.rig.link) as Arc<dyn LogPeer>;
    let counted = wire.then(|| {
        let counted = Arc::new(Wire::default());
        *r.rig.link.wire.lock().unwrap() = Some(Arc::clone(&counted));
        counted
    });
    let at = Instant::now();
    let closed = close_epoch(
        &ensembles,
        &link,
        "w",
        epoch,
        CloseConfig {
            seal_timeout: QuorumConfig::default().seal_timeout,
        },
    )
    .unwrap();
    let took = at.elapsed();
    *r.rig.link.wire.lock().unwrap() = None;
    if let Some(counted) = counted {
        super::bytes::print_take(&format!("recovery lag {lag}"), &counted, 0);
    }
    let (reads, writes) = register.counts();
    assert_eq!(closed.last, Some(last));
    assert_eq!(closed.recovered, lag, "recovered entries equal the lag");
    let recovered = Span {
        entries: closed.recovered,
        bytes: r
            .rig
            .link
            .recovered_bytes
            .load(std::sync::atomic::Ordering::Relaxed),
    };
    // The seal is already in place: sealing again answers what each
    // replica holds without changing it.
    let sealed = |node: &str| r.rig.link.replica(node).seal("w", epoch).unwrap();
    let (a, b) = (sealed(ahead), sealed(behind));
    let lac = a.lac.max(b.lac);
    let trim = a.trim.max(a.start.unwrap_or(0));
    let bound = span(
        &r.rig,
        ahead,
        epoch,
        lac.map_or(0, |c| c.saturating_add(1)),
        last,
    );
    let unbounded = span(&r.rig, ahead, epoch, trim, last);
    let kb = |s: Span| s.bytes as f64 / 1e3;
    println!(
        "recovery  lag {lag:>5}  rtt {:.1}ms  L {last:>6} LAC {:>6} trim {trim:>3}  as built {:>5} entries {:>9.1} KB  (LAC,L] {:>5} entries {:>7.1} KB  trim..L {:>6} entries {:>9.1} KB  close {:>6.1} ms (register {reads} reads {writes} writes {:.1} ms)",
        rtt.as_secs_f64() * 1e3,
        lac.map_or_else(|| "-".to_owned(), |c| c.to_string()),
        recovered.entries,
        kb(recovered),
        bound.entries,
        kb(bound),
        unbounded.entries,
        kb(unbounded),
        took.as_secs_f64() * 1e3,
        register.waited().as_secs_f64() * 1e3,
    );
    assert_eq!(r.store.meter().total(), 0, "a quorum run made S3 requests");
}

#[test]
#[ignore = "a measurement, run by hand"]
fn recovery_bytes_by_lag() {
    let lags = list("QUORUM_MEASURE_LAGS", &[0u64, 100, 1_000]);
    let base = list("QUORUM_MEASURE_BASE", &[1_000u64])[0];
    let rtt = Duration::from_micros(list("QUORUM_MEASURE_RTT_US", &[2000u64])[0]);
    for &lag in &lags {
        run(lag, base, rtt, false);
    }
}
