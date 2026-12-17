//! Which replica a takeover reader asks, and how much a take reads
//! (docs/specs/ebs-quorum-index/SPEC.md, replica choice and read size).

// ARITH: counts and sequence numbers here are fixture sizes; an overflow
// panics the test in a debug build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::time::Duration;

use oss_blob::StateStore;
use oss_writer::log::quorum::{CloseConfig, LogPeer};
use oss_writer::log::{NodeLogTakeover, QuorumSource, TakeoverError};

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{rec, shard, window};

fn roomy() -> oss_writer::log::quorum::QuorumConfig {
    oss_writer::log::quorum::QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        ..config()
    }
}

fn successor(r: &CRig) -> NodeLogTakeover {
    NodeLogTakeover::quorum(QuorumSource::new(
        "w",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        // Past the slow replica's wait: its seal is part of the quorum.
        CloseConfig {
            seal_timeout: Duration::from_secs(5),
        },
    ))
}

fn count(t: &NodeLogTakeover, n: u32) -> usize {
    let mut records = 0;
    t.for_each_record(&shard(n), |_| {
        records += 1;
        Ok::<(), TakeoverError>(())
    })
    .unwrap();
    records
}

fn reads_to(r: &CRig, node: &str) -> u64 {
    r.rig
        .link
        .reads_to
        .lock()
        .unwrap()
        .get(node)
        .copied()
        .unwrap_or(0)
}

/// Writes `per` entries for each of `shards` shards, each shard's entries
/// together, and stops the writer.
fn regions(r: &CRig, shards: u32, per: i64) {
    for n in 1..=shards {
        for i in 1..=per {
            r.committer
                .commit(&shard(n), 1, &[rec(&format!("s{n}-{i}"), i)])
                .unwrap();
            // Both peers hold every entry before the writer stops.
            r.settle();
        }
    }
    r.rig.link.set("w", Mode::Down);
}

#[test]
fn a_slow_replica_is_asked_once_measured_and_serves_when_the_fast_one_fails() {
    let r = crig(roomy(), window(0));
    regions(&r, 4, 20);
    let peers = peers_of(&r.rig, 1);
    let (slow, fast) = (peers[1].clone(), peers[2].clone());
    // Two seconds: far past any in-process read, also one held up by a
    // loaded runner (at 250 ms a fast read that waited for its thread was
    // measured slower, and the slow replica was asked again).
    r.rig.link.set(&slow, Mode::Slow(Duration::from_secs(2)));
    let t = successor(&r);
    for n in 1..=4 {
        assert_eq!(count(&t, n), 20);
        t.release();
    }
    // Each replica is measured once at most before the fastest serves.
    let slow_reads = reads_to(&r, &slow);
    assert!(slow_reads <= 1, "{slow_reads} reads from the slow replica");
    assert!(reads_to(&r, &fast) >= 4);
    // The fast one failing, the slow one serves and replay completes.
    r.rig
        .link
        .set(&slow, Mode::Slow(Duration::from_millis(250)));
    r.rig
        .link
        .failing_reads
        .lock()
        .unwrap()
        .insert(fast.clone());
    for n in 1..=4 {
        assert_eq!(count(&t, n), 20);
        t.release();
    }
    assert!(reads_to(&r, &slow) > slow_reads);
}

#[test]
fn takes_of_shards_written_apart_read_about_the_journal_once() {
    let r = crig(roomy(), window(0));
    regions(&r, 4, 25);
    let peer = peers_of(&r.rig, 1)[1].clone();
    let journal: u64 = held(&r.rig, &peer, 1, 99)
        .iter()
        .map(|(_, b)| b.len() as u64)
        .sum();
    let t = successor(&r);
    t.fence_all().unwrap();
    let fenced = t.quorum_reads().unwrap().bytes;
    for n in 1..=4 {
        assert_eq!(count(&t, n), 25);
        t.release();
    }
    let took = t.quorum_reads().unwrap().bytes.saturating_sub(fenced);
    // Each take reads its shard's entries, never the span to `L`.
    assert!(
        took.saturating_mul(10) <= journal.saturating_mul(12),
        "{took} bytes read for a {journal} byte journal"
    );
}

/// Writes `runs` entries of shard 1, each followed by `gap` of shard 2,
/// and stops the writer: shard 1's runs are one entry, `gap` apart.
fn sparse(r: &CRig, runs: i64, gap: i64) {
    for k in 0..runs {
        r.committer
            .commit(&shard(1), 1, &[rec(&format!("a{k}"), k + 1)])
            .unwrap();
        for i in 0..gap {
            let seq = k * gap + i + 1;
            r.committer
                .commit(&shard(2), 1, &[rec(&format!("b{seq}"), seq)])
                .unwrap();
        }
    }
    r.rig.link.set("w", Mode::Down);
}

#[test]
fn a_take_reads_across_gaps_of_16_entries_in_one_read() {
    let r = crig(roomy(), window(0));
    sparse(&r, 10, 16);
    let t = successor(&r);
    t.fence_all().unwrap();
    let fenced = t.quorum_reads().unwrap().calls;
    assert_eq!(count(&t, 1), 10);
    assert_eq!(t.quorum_reads().unwrap().calls.saturating_sub(fenced), 1);
}

#[test]
fn a_sparse_shards_take_reads_its_entries_not_the_long_gaps() {
    let r = crig(roomy(), window(0));
    // Gaps of 17 entries, one past the most a read covers.
    sparse(&r, 10, 17);
    let peer = peers_of(&r.rig, 1)[1].clone();
    let own: u64 = (0..10u64)
        .map(|k| held_from(&r.rig, &peer, 1, k * 18, k * 18)[0].1.len() as u64)
        .sum();
    let t = successor(&r);
    t.fence_all().unwrap();
    let fenced = t.quorum_reads().unwrap();
    assert_eq!(count(&t, 1), 10);
    let reads = t.quorum_reads().unwrap();
    // One read a run, each its one entry.
    assert_eq!(reads.calls.saturating_sub(fenced.calls), 10);
    assert_eq!(reads.bytes.saturating_sub(fenced.bytes), own);
}

#[test]
fn a_fast_replica_that_failed_once_serves_again_after_a_probe() {
    let r = crig(roomy(), window(0));
    sparse(&r, 80, 20);
    let peers = peers_of(&r.rig, 1);
    let (slow, fast) = (peers[1].clone(), peers[2].clone());
    r.rig.link.set(&slow, Mode::Slow(Duration::from_millis(30)));
    let t = successor(&r);
    t.fence_all().unwrap();
    // One failed read at the fast replica: the slow one serves.
    r.rig
        .link
        .failing_reads
        .lock()
        .unwrap()
        .insert(fast.clone());
    assert_eq!(count(&t, 1), 80);
    t.release();
    r.rig.link.failing_reads.lock().unwrap().remove(&fast);
    // Within one probe interval (80 reads here) the replica ranked second
    // is asked first once and found fast again.
    assert_eq!(count(&t, 1), 80);
    t.release();
    let (slow_before, fast_before) = (reads_to(&r, &slow), reads_to(&r, &fast));
    assert_eq!(count(&t, 1), 80);
    let fast_reads = reads_to(&r, &fast).saturating_sub(fast_before);
    let slow_reads = reads_to(&r, &slow).saturating_sub(slow_before);
    // From then on it serves, the slow one asked only by a probe.
    assert!(
        fast_reads >= 78 && slow_reads <= 2,
        "fast {fast_reads}, slow {slow_reads} reads after recovering"
    );
}
