//! A successor reading a dead writer's quorum log
//! (docs/specs/ebs-quorum-takeover AC-5, AC-15, D3): open epochs closed
//! first, records read from the replicas up to `L`, replicas tried in
//! turn, and nothing from S3.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, S3Op, StateStore};
use oss_cluster::log_ensemble::Ensembles;
use oss_format::EnsembleState;
use oss_format::node_log_format::decode_quorum;
use oss_writer::log::quorum::{CloseConfig, LogPeer};
use oss_writer::log::{NodeLogTakeover, QuorumSource, TakeoverError};

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{rec, shard, window};

fn successor(r: &CRig) -> NodeLogTakeover {
    NodeLogTakeover::quorum(QuorumSource::new(
        "w",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        CloseConfig {
            seal_timeout: Duration::from_millis(500),
        },
    ))
}

fn roomy() -> oss_writer::log::quorum::QuorumConfig {
    oss_writer::log::quorum::QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        ..config()
    }
}

fn ids(t: &NodeLogTakeover, n: u32) -> Result<Vec<String>, TakeoverError> {
    let mut ids = Vec::new();
    t.for_each_record(&shard(n), |r| {
        ids.push(r.id().to_owned());
        Ok::<(), TakeoverError>(())
    })?;
    Ok(ids)
}

fn state_of(r: &CRig, epoch: u64) -> EnsembleState {
    Ensembles::new(r.rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(epoch)
        .unwrap()
        .state
}

/// Three windows: shard 1 `a`, shard 2 `b`, shard 1 `c`, at 0, 1 and 2.
fn three(r: &CRig) {
    for (n, id, seq) in [(1, "a", 1), (2, "b", 1), (1, "c", 2)] {
        r.committer.commit(&shard(n), 1, &[rec(id, seq)]).unwrap();
        // Every replica holds every entry, so a close recovers nothing.
        r.settle();
    }
}

#[test]
fn a_dead_writers_records_are_read_from_its_replicas_after_its_epoch_closes() {
    let r = crig(roomy(), window(0));
    three(&r);
    r.rig.link.set("w", Mode::Down);
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), ["a", "c"]);
    assert_eq!(ids(&t, 2).unwrap(), ["b"]);
    assert_eq!(state_of(&r, 1), EnsembleState::Closed(Some(2)));
    assert_eq!(t.ends().unwrap().get(&1), Some(&3), "read up to L");
    assert!(t.holds(&shard(1)).unwrap());
    assert_eq!(t.max_seq_no_of(&shard(1)).unwrap(), 2);
    assert_eq!(r.store.meter().count(S3Op::Get), 0, "nothing from S3");
    assert_eq!(t.predecessor(), "w");
}

#[test]
fn reads_go_to_the_next_replica_and_seal_one_not_yet_sealed() {
    use std::sync::atomic::Ordering::Relaxed;
    let r = crig(roomy(), window(0));
    three(&r);
    let peers = peers_of(&r.rig, 1);
    let (b, c) = (peers[1].clone(), peers[2].clone());
    // The writer's own copy misses the close (its peers seal), then only
    // it answers: its first read is refused not sealed, it is sealed and
    // read again.
    r.rig.link.set("w", Mode::Down);
    let t = successor(&r);
    t.fence_all().unwrap();
    // The fence's seal to the writer's copy, past its quorum, is counted
    // before the one below.
    seals_reach(&r.rig.link, u64::try_from(peers.len()).unwrap());
    r.rig.link.set("w", Mode::Up);
    r.rig.link.set(&b, Mode::Down);
    r.rig.link.set(&c, Mode::Down);
    let (seals, reads) = (
        r.rig.link.calls[0].load(Relaxed),
        r.rig.link.calls[1].load(Relaxed),
    );
    assert_eq!(ids(&t, 1).unwrap(), ["a", "c"]);
    assert_eq!(
        r.rig.link.calls[0].load(Relaxed).saturating_sub(seals),
        1,
        "one seal"
    );
    assert!(
        r.rig.link.calls[1].load(Relaxed).saturating_sub(reads) >= 2,
        "refused, then read"
    );
    // Every replica gone after a fresh reader fenced: entry 1, which the
    // index names for shard 2, fails, never skipped.
    r.rig.link.set("w", Mode::Down);
    r.rig.link.set(&b, Mode::Up);
    r.rig.link.set(&c, Mode::Up);
    let fresh = successor(&r);
    fresh.fence_all().unwrap();
    r.rig.link.set(&b, Mode::Down);
    r.rig.link.set(&c, Mode::Down);
    assert!(matches!(ids(&fresh, 2), Err(TakeoverError::Quorum(_))));
}

#[test]
fn a_fixed_log_takes_a_pinned_number_of_reads() {
    let r = crig(roomy(), window(0));
    three(&r);
    r.rig.link.set("w", Mode::Down);
    let source = QuorumSource::new(
        "w",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        CloseConfig::default(),
    );
    let t = NodeLogTakeover::quorum(source);
    assert_eq!(ids(&t, 1).unwrap(), ["a", "c"]);
    assert_eq!(ids(&t, 2).unwrap(), ["b"]);
    let reads = t.quorum_reads().unwrap();
    assert_eq!(reads.closed, 1);
    let entries: Vec<Vec<u8>> = (0..=2)
        .map(|n| {
            held(&r.rig, &peers_of(&r.rig, 1)[1], 1, n)
                .last()
                .map(|(_, b)| b.clone())
                .unwrap()
        })
        .collect();
    let whole: u64 = entries.iter().map(|b| b.len() as u64).sum();
    let header = |b: &[u8]| decode_quorum(b).unwrap().body_offset;
    let headers: u64 = entries.iter().map(|b| header(b)).sum();
    // Entry 2's header alone at the fence; then the headers of 0 to 2 for
    // the fence's scan; then 0 to 2 whole for the take.
    assert_eq!(
        reads.bytes,
        header(&entries[2])
            .saturating_add(headers)
            .saturating_add(whole)
    );
    let reads = reads.calls;
    // The last header: one read failing at the dead writer, one served by
    // a peer; then the headers of 0 to 2 in one read for the scan, from
    // the other peer, not yet measured; then each take reads from its
    // shard's first entry to its last: 0 to 2 for shard 1, kept, so shard
    // 2's entry 1 is read already.
    assert_eq!(reads, 4);
}

#[test]
fn a_predecessor_opening_a_later_epoch_is_read_after_a_refresh() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), ["a"]);
    // Alive after all, the predecessor writes on in a later epoch (a new
    // process of it here, as the old one's epoch is fenced).
    let again = crig_on(&r);
    again.commit(&shard(1), 1, &[rec("b", 2)]).unwrap();
    assert_eq!(ids(&t, 1).unwrap(), ["a"], "kept until refreshed");
    t.refresh().unwrap();
    assert_eq!(ids(&t, 1).unwrap(), ["a", "b"]);
    assert_eq!(state_of(&r, 2), EnsembleState::Closed(Some(0)));
}

/// A second committer of node `w` over the same register and replicas.
fn crig_on(r: &CRig) -> oss_writer::log::NodeLogCommitter {
    let log = oss_writer::log::quorum::QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.rig.fleet))),
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.rig.own))),
        roomy(),
    );
    let (_, node_log) = crate::common::emulated();
    oss_writer::log::NodeLogCommitter::quorum(
        node_log,
        log,
        Box::new(Arc::new(crate::common::committer::Admission::default())),
        window(0),
    )
}

#[test]
fn an_entry_below_a_replicas_trim_is_published_and_skipped() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    // Every replica takes the next append, and the trim it carries.
    r.settle();
    r.committer.on_published(
        &shard(1),
        oss_writer::log::Position {
            epoch: 1,
            ordinal: 0,
        },
    );
    // The trim point rides the next append to every replica it reaches,
    // the writer's own copy first.
    r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    r.settle();
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), Vec::<String>::new(), "no longer named");
    let run = [oss_format::OrdinalRange { from: 0, to: 0 }];
    let mut got = Vec::new();
    t.for_each_record_in(1, &run, &shard(1), |rec| {
        got.push(rec.id().to_owned());
        Ok::<(), TakeoverError>(())
    })
    .unwrap();
    assert!(
        got.is_empty(),
        "the writer's copy proves it published: {got:?}"
    );
    assert_eq!(ids(&t, 2).unwrap(), ["b"]);
}

/// Moves every range of an answer from `nodes` past its buffer.
fn ranges_outside(r: &CRig, nodes: Vec<String>) {
    *r.rig.link.edit_read.lock().unwrap() = Some(Box::new(move |node, read| {
        if nodes.iter().any(|n| n == node) {
            for (_, range) in &mut read.entries {
                *range = range.start.saturating_add(1 << 30)..range.end.saturating_add(1 << 30);
            }
        }
    }));
}

#[test]
fn a_malformed_answer_goes_to_the_next_replica_and_fails_when_all_send_one() {
    let r = crig(roomy(), window(0));
    three(&r);
    let peers = peers_of(&r.rig, 1);
    r.rig.link.set("w", Mode::Down);
    ranges_outside(&r, vec![peers[1].clone()]);
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), ["a", "c"]);
    assert_eq!(ids(&t, 2).unwrap(), ["b"]);
    ranges_outside(&r, peers);
    let fresh = successor(&r);
    assert!(matches!(ids(&fresh, 1), Err(TakeoverError::Quorum(_))));
}

#[test]
fn an_entry_naming_another_slot_fails_the_read() {
    let r = crig(roomy(), window(0));
    three(&r);
    r.rig.link.set("w", Mode::Down);
    // From here every answer serves its last entry's bytes in each slot.
    *r.rig.link.edit_read.lock().unwrap() = Some(Box::new(|_, read| {
        if let Some((_, last)) = read.entries.last().cloned() {
            for (_, range) in &mut read.entries {
                *range = last.clone();
            }
        }
    }));
    let fresh = successor(&r);
    // The fence reads every entry of the span to derive the index, so it
    // fails first.
    assert!(matches!(fresh.fence_all(), Err(TakeoverError::Quorum(_))));
    assert!(matches!(ids(&fresh, 2), Err(TakeoverError::Quorum(_))));
}

#[test]
fn a_run_read_before_any_fence_closes_and_reads_the_epoch() {
    let r = crig(roomy(), window(0));
    three(&r);
    r.rig.link.set("w", Mode::Down);
    let t = successor(&r);
    let run = [oss_format::OrdinalRange { from: 0, to: 2 }];
    let mut got = Vec::new();
    t.for_each_record_in(1, &run, &shard(1), |rec| {
        got.push(rec.id().to_owned());
        Ok::<(), TakeoverError>(())
    })
    .unwrap();
    assert_eq!(got, ["a", "c"]);
    // An epoch the register does not hold is an error, not an empty one.
    let missing = t.for_each_record_in(7, &run, &shard(1), |_| Ok::<(), TakeoverError>(()));
    assert!(matches!(missing, Err(TakeoverError::Quorum(_))));
}

#[test]
fn many_epochs_a_crash_looped_predecessor_left_open_close_in_one_round() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let register = Ensembles::new(r.rig.state.as_ref(), "t/", "w").unwrap();
    let mut read = register.read().unwrap();
    let fragment = read.epoch(1).unwrap().fragments[0].clone();
    for n in 2..=10u8 {
        read = register.open(&read, [n; 16], fragment.clone()).unwrap();
    }
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), ["a"]);
    assert_eq!(t.quorum_reads().unwrap().closed, 10);
    for epoch in 1..=10 {
        assert!(matches!(state_of(&r, epoch), EnsembleState::Closed(_)));
    }
}

#[test]
fn the_same_predecessor_alive_after_its_seal_writes_on_and_is_read_after_a_refresh() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let t = successor(&r);
    assert_eq!(ids(&t, 1).unwrap(), ["a"]);
    // The sealed epoch refuses the next window; the one after lands in
    // the next epoch, which this process opens itself.
    assert!(r.committer.commit(&shard(1), 1, &[rec("b", 2)]).is_err());
    let c = r.committer.commit(&shard(1), 1, &[rec("c", 3)]).unwrap();
    assert_eq!(c.map(|p| p.epoch), Some(2));
    // A reader on another node seals the predecessor's live epoch 2 here;
    // a takeover whose predecessor is this node must not (D4, sub-slice 3e).
    t.refresh().unwrap();
    assert_eq!(ids(&t, 1).unwrap(), ["a", "c"], "b never landed");
    assert_eq!(state_of(&r, 2), EnsembleState::Closed(Some(0)));
}
