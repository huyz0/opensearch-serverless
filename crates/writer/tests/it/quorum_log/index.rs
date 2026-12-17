//! A quorum entry carries no running index; the takeover reader derives
//! it at fence from the entries between `L`'s trim point and `L`
//! (docs/specs/ebs-quorum-index/SPEC.md).

use std::sync::Arc;
use std::time::Duration;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::node_log_format::{decode_quorum, encode_quorum};
use oss_format::{EnsembleState, ShardBatch, WalRecord};
use oss_writer::log::quorum::{CloseConfig, LogPeer};
use oss_writer::log::{
    CommitError, LogError, NodeLogTakeover, Position, QuorumSource, TakeoverError,
};
use oss_writer::log_commit::commit_key;

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{rec, shard, window};

fn roomy() -> oss_writer::log::quorum::QuorumConfig {
    oss_writer::log::quorum::QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        ..config()
    }
}

fn source(r: &CRig) -> QuorumSource {
    QuorumSource::new(
        "w",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        "t/",
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        CloseConfig {
            seal_timeout: Duration::from_millis(500),
        },
    )
}

fn ids(t: &NodeLogTakeover, n: u32) -> Result<Vec<String>, TakeoverError> {
    let mut ids = Vec::new();
    t.for_each_record(&shard(n), |r| {
        ids.push(r.id().to_owned());
        Ok::<(), TakeoverError>(())
    })?;
    Ok(ids)
}

#[test]
fn a_shard_written_once_among_busy_ones_is_found_though_the_last_entry_lacks_it() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("rare", 1)]).unwrap();
    for i in 1..=40 {
        r.committer
            .commit(&shard(2), 1, &[rec(&format!("busy-{i}"), i)])
            .unwrap();
    }
    r.rig.link.set("w", Mode::Down);
    let t = NodeLogTakeover::quorum(source(&r));
    assert_eq!(ids(&t, 1).unwrap(), ["rare"]);
    assert_eq!(ids(&t, 2).unwrap().len(), 40);
    let named: Vec<u32> = t.named().unwrap().into_iter().map(|s| s.shard).collect();
    assert_eq!(named, [1, 2]);
}

#[test]
fn entries_below_the_last_entrys_trim_point_are_neither_scanned_nor_replayed() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    r.committer.commit(&shard(1), 1, &[rec("b", 2)]).unwrap();
    r.committer.commit(&shard(2), 1, &[rec("x", 1)]).unwrap();
    // Shard 1 published through entry 1: the trim point moves to 2.
    r.committer.on_published(
        &shard(1),
        Position {
            epoch: 1,
            ordinal: 1,
        },
    );
    r.committer.commit(&shard(2), 1, &[rec("y", 2)]).unwrap();
    r.committer.commit(&shard(1), 1, &[rec("c", 3)]).unwrap();
    r.rig.link.set("w", Mode::Down);
    let t = NodeLogTakeover::quorum(source(&r));
    t.fence_all().unwrap();
    // Every read, the scan's included, asks from the trim point (2) on.
    let froms = r.rig.link.read_froms.lock().unwrap().clone();
    assert!(
        !froms.is_empty() && froms.iter().all(|f| *f >= 2),
        "{froms:?}"
    );
    assert_eq!(ids(&t, 1).unwrap(), ["c"]);
    assert_eq!(ids(&t, 2).unwrap(), ["x", "y"]);
}

#[test]
fn a_fence_keeps_no_entries_once_it_ends_whatever_its_outcome() {
    let r = crig(roomy(), window(0));
    for (i, n) in [1u32, 2, 1, 2].into_iter().enumerate() {
        r.committer
            .commit(&shard(n), 1, &[rec(&format!("d{i}"), i as i64 + 1)])
            .unwrap();
    }
    r.rig.link.set("w", Mode::Down);
    // A reader the janitor keeps fences and never takes: nothing stays.
    let kept = NodeLogTakeover::quorum(source(&r));
    assert_eq!(kept.named().unwrap().len(), 2);
    let reads = kept.quorum_reads().unwrap();
    assert!(reads.bytes > 0);
    assert_eq!(reads.kept, 0);
    // Nor after a fence that fails partway through its scan.
    let failed = NodeLogTakeover::quorum(source(&r).with_max_runs(3));
    assert!(failed.fence_all().is_err());
    assert_eq!(failed.quorum_reads().unwrap().kept, 0);
}

#[test]
fn a_span_past_the_index_bound_fails_the_fence() {
    let r = crig(roomy(), window(0));
    for (i, n) in [1u32, 2, 1, 2].into_iter().enumerate() {
        r.committer
            .commit(&shard(n), 1, &[rec(&format!("d{i}"), i as i64 + 1)])
            .unwrap();
    }
    r.rig.link.set("w", Mode::Down);
    // Four runs (each shard twice, never adjacent).
    let tight = NodeLogTakeover::quorum(source(&r).with_max_runs(3));
    assert!(matches!(tight.fence_all(), Err(TakeoverError::Quorum(_))));
    let roomy = NodeLogTakeover::quorum(source(&r).with_max_runs(4));
    assert_eq!(ids(&roomy, 1).unwrap(), ["d0", "d2"]);
}

#[test]
fn a_cap_on_header_bytes_counts_every_header_the_scan_reads() {
    let r = crig(roomy(), window(0));
    for i in 1..=3 {
        r.committer
            .commit(&shard(1), 1, &[rec(&format!("d{i}"), i)])
            .unwrap();
    }
    r.rig.link.set("w", Mode::Down);
    // Every entry here has one slice of one shard: one header length (the
    // committer's entries name its log's node, `node-1`).
    let record = rec("d1", 1);
    let encoded: Vec<_> = std::slice::from_ref(&record)
        .iter()
        .map(|r: &WalRecord<'_>| r.encode().unwrap())
        .collect();
    let key = shard(1);
    let one = encode_quorum(
        "node-1",
        1,
        2,
        0,
        &[ShardBatch {
            shard: &key,
            term: 1,
            records: &encoded,
        }],
    )
    .unwrap()
    .header
    .body_offset;
    let capped = NodeLogTakeover::quorum(source(&r));
    // The last header alone fits; the three scanned do not.
    assert!(matches!(
        capped.named_within(Some(one.saturating_mul(2))),
        Err(TakeoverError::Log(LogError::HeaderTooLarge { .. }))
    ));
    // A fence held from a take without the cap answers it the same.
    let held = NodeLogTakeover::quorum(source(&r));
    held.fence_all().unwrap();
    assert!(matches!(
        held.named_within(Some(one.saturating_mul(2))),
        Err(TakeoverError::Log(LogError::HeaderTooLarge { .. }))
    ));
    let roomy = NodeLogTakeover::quorum(source(&r));
    assert_eq!(
        roomy
            .named_within(Some(one.saturating_mul(3)))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn an_unknown_entry_resent_is_replayed_once() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let peers = peers_of(&r.rig, 1);
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Down);
    }
    // On the writer's own copy only: unknown, kept at its slot.
    let unknown = r.committer.commit(&shard(2), 1, &[rec("b", 1)]);
    assert!(
        matches!(unknown, Err(CommitError::Quorum(_))),
        "{unknown:?}"
    );
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Up);
    }
    // The next window resends it with the same bytes and lands after it.
    r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap();
    r.rig.link.set("w", Mode::Down);
    let t = NodeLogTakeover::quorum(source(&r));
    assert_eq!(ids(&t, 1).unwrap(), ["a"]);
    assert_eq!(ids(&t, 2).unwrap(), ["b"]);
    assert_eq!(ids(&t, 3).unwrap(), ["c"]);
    let named: Vec<u32> = t.named().unwrap().into_iter().map(|s| s.shard).collect();
    assert_eq!(named, [1, 2, 3]);
}

#[test]
fn an_unknown_entry_that_ended_its_epoch_is_replayed_only_where_the_epoch_closed_past_it() {
    let r = crig(
        oss_writer::log::quorum::QuorumConfig {
            max_unknown: 1,
            ..roomy()
        },
        window(0),
    );
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let peers = peers_of(&r.rig, 1);
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Down);
    }
    assert!(r.committer.commit(&shard(2), 1, &[rec("b", 1)]).is_err());
    for p in &peers[1..] {
        r.rig.link.set(p, Mode::Up);
    }
    // Epoch 1 ends and closes; the window lands in epoch 2.
    r.committer.commit(&shard(3), 1, &[rec("c", 1)]).unwrap();
    let closed = Ensembles::new(r.rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap()
        .epoch(1)
        .unwrap()
        .state;
    r.rig.link.set("w", Mode::Down);
    let t = NodeLogTakeover::quorum(source(&r));
    let b = ids(&t, 2).unwrap();
    match closed {
        // The writer's copy was in the seal quorum: entry 1 landed.
        EnsembleState::Closed(Some(1)) => assert_eq!(b, ["b"]),
        // It was not: entry 1 is past `L` and never replayed.
        EnsembleState::Closed(Some(0)) => assert!(b.is_empty(), "{b:?}"),
        other => panic!("epoch 1 is {other:?}"),
    }
    assert_eq!(ids(&t, 1).unwrap(), ["a"]);
    assert_eq!(ids(&t, 3).unwrap(), ["c"]);
}

#[test]
fn commit_keys_in_a_quorum_log_are_read_but_never_named() {
    let r = crig(roomy(), window(0));
    let key = commit_key(&shard(1));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    r.committer.commit(&key, 1, &[rec("commit", 1)]).unwrap();
    r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    r.rig.link.set("w", Mode::Down);
    let t = NodeLogTakeover::quorum(source(&r));
    let named: Vec<u32> = t.named().unwrap().into_iter().map(|s| s.shard).collect();
    assert_eq!(named, [1, 2], "the commit key is not a shard");
    let mut logged = Vec::new();
    t.for_each_record(&key, |rec| {
        logged.push(rec.id().to_owned());
        Ok::<(), TakeoverError>(())
    })
    .unwrap();
    assert_eq!(logged, ["commit"]);
}

#[test]
fn a_fence_reads_only_the_headers_of_the_span() {
    let r = crig(roomy(), window(0));
    // Large bodies: whole entries would dwarf their headers.
    let body = format!("{{\"a\":\"{}\"}}", "x".repeat(4_000));
    for i in 0..30u32 {
        let doc = WalRecord::index(format!("d{i}"), body.as_str(), i64::from(i) + 1, 1, 1);
        r.committer.commit(&shard(i % 3), 1, &[doc]).unwrap();
        // The peer read below then holds every entry.
        r.settle();
    }
    r.rig.link.set("w", Mode::Down);
    let peer = peers_of(&r.rig, 1)[1].clone();
    let entries = held(&r.rig, &peer, 1, 29);
    assert_eq!(entries.len(), 30);
    let header = |b: &[u8]| decode_quorum(b).unwrap().body_offset;
    let headers: u64 = entries.iter().map(|(_, b)| header(b)).sum();
    let whole: u64 = entries.iter().map(|(_, b)| b.len() as u64).sum();
    let t = NodeLogTakeover::quorum(source(&r));
    t.fence_all().unwrap();
    let reads = t.quorum_reads().unwrap();
    // The last entry's header, then every header of the span in one read.
    assert_eq!(reads.bytes, header(&entries[29].1).saturating_add(headers));
    assert!(
        reads.bytes.saturating_mul(10) < whole,
        "{} of {whole}",
        reads.bytes
    );
    for n in 0..3 {
        assert_eq!(ids(&t, n).unwrap().len(), 10);
    }
}

#[test]
fn a_span_past_one_headers_read_is_scanned_in_several() {
    let r = crig(roomy(), window(0));
    // Entries of about 1 MiB: past the first, a headers read reads at most
    // a whole read's bytes from disk, so 20 of them take two reads.
    let body = format!("{{\"a\":\"{}\"}}", "x".repeat(1 << 20));
    for i in 0..20u32 {
        let doc = WalRecord::index(format!("d{i}"), body.as_str(), i64::from(i) + 1, 1, 1);
        r.committer.commit(&shard(i % 2), 1, &[doc]).unwrap();
    }
    r.rig.link.set("w", Mode::Down);
    let t = NodeLogTakeover::quorum(source(&r));
    assert_eq!(t.named().unwrap().len(), 2);
    // The last header: refused at the dead writer, served by a peer; then
    // the span in two headers reads.
    assert_eq!(t.quorum_reads().unwrap().calls, 4);
    for n in 0..2 {
        assert_eq!(ids(&t, n).unwrap().len(), 10);
    }
}
