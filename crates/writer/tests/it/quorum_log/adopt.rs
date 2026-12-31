//! A take of an `ebs` shard replays its writers' quorum logs
//! (docs/specs/ebs-quorum-takeover D3, D4, D8): one reader per node and
//! log class, read again from the register at each take, and never
//! closing an epoch of this process.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, StateStore};
use oss_cluster::heads::shard_head_key;
use oss_cluster::log_ensemble::Ensembles;
use oss_format::{EnsembleState, ShardHead, WalRecord};
use oss_writer::log::quorum::{CloseConfig, LogPeer};
use oss_writer::log::{NodeLogTakeover, OwnEpochs, QuorumSource, TakeoverError};
use oss_writer::publish::{PublishError, Published};
use oss_writer::takeover::{
    AdoptError, Engine, HeadWriters, LogClass, Predecessors, Settled, adopt, adopt_from,
};

use super::committer::{CRig, crig};
use super::rig::*;
use crate::common::committer::{rec, shard, window};

/// An engine that notes the records offered and applies none, so nothing
/// is published.
#[derive(Default)]
struct Noting(Vec<String>);

impl Engine for Noting {
    fn committed_through(&self) -> i64 {
        -1
    }
    fn replay(&mut self, record: &WalRecord<'_>) -> Result<bool, String> {
        self.0.push(record.id().to_owned());
        Ok(false)
    }
    fn buffered_bytes(&self) -> usize {
        0
    }
    fn flush(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn publish(&mut self, _term: u64) -> Result<Published, PublishError> {
        unreachable!("nothing is applied")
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

/// Predecessors whose S3 log of every node is absent and whose quorum log
/// of `w` is read from the rig.
fn predecessors(r: &CRig) -> Predecessors {
    let state = Arc::clone(&r.rig.state) as Arc<dyn StateStore>;
    let link = Arc::clone(&r.rig.link) as Arc<dyn LogPeer>;
    Predecessors::new(Box::new(|_| Ok(None))).with_quorum(Box::new(move |writer| {
        Ok(Some(Arc::new(NodeLogTakeover::quorum(QuorumSource::new(
            writer,
            Arc::clone(&state),
            "t/",
            Arc::clone(&link),
            CloseConfig {
                seal_timeout: Duration::from_millis(500),
            },
        )))))
    }))
}

fn won(r: &CRig, n: u32, term: i64) -> ShardHead {
    let head = ShardHead {
        index: "logs".to_owned(),
        shard: n,
        term,
        owner_node_id: Some("node-2".to_owned()),
        owner_ephemeral_id: Some("e2".to_owned()),
        lease_expires_at_millis: 1_000_000,
        index_uuid: Some(format!("uuid-{n}")),
        writers: vec!["w".to_owned()],
        sealed: false,
    };
    let key = shard_head_key("", "logs", n);
    let bytes = head.to_bytes().unwrap();
    if r.store.create_register(&key, &bytes).is_err() {
        let mut buf = vec![0u8; 1 << 16];
        let read = r.store.read_register(&key, &mut buf).unwrap().unwrap();
        r.store
            .swap_register(&key, read.generation, &bytes)
            .unwrap();
    }
    head
}

fn heads(r: &CRig) -> HeadWriters {
    HeadWriters::new(Arc::clone(&r.store) as Arc<dyn BlobStore>, "")
}

#[test]
fn an_ebs_take_replays_the_quorum_log_and_reads_it_again_at_the_next_take() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    r.committer.commit(&shard(2), 1, &[rec("b", 1)]).unwrap();
    let preds = predecessors(&r);
    let mut engine = Noting::default();
    let done = adopt_from(
        &shard(1),
        &won(&r, 1, 2),
        &preds,
        LogClass::Quorum,
        &mut engine,
        &heads(&r),
        usize::MAX,
    )
    .unwrap();
    assert_eq!(engine.0, ["a"]);
    assert_eq!(done.settled, Settled::Cleared);
    // The writer, alive after its seal, writes shard 2 on in epoch 2; the
    // next take of the batch closes and reads that epoch too.
    assert!(r.committer.commit(&shard(2), 1, &[rec("c", 2)]).is_err());
    r.committer.commit(&shard(2), 1, &[rec("d", 3)]).unwrap();
    let mut engine = Noting::default();
    adopt_from(
        &shard(2),
        &won(&r, 2, 2),
        &preds,
        LogClass::Quorum,
        &mut engine,
        &heads(&r),
        usize::MAX,
    )
    .unwrap();
    assert_eq!(engine.0, ["b", "d"]);
    // A hybrid take of the same node reads its S3 log, absent here.
    let mut engine = Noting::default();
    let done = adopt(
        &shard(1),
        &won(&r, 1, 3),
        &preds,
        &mut engine,
        &heads(&r),
        usize::MAX,
    )
    .unwrap();
    assert!(engine.0.is_empty());
    assert_eq!(done.settled, Settled::NothingToClear);
}

#[test]
fn an_ebs_take_on_a_node_reading_no_quorum_log_fails() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let preds = Predecessors::new(Box::new(|_| Ok(None)));
    let failed = adopt_from(
        &shard(1),
        &won(&r, 1, 2),
        &preds,
        LogClass::Quorum,
        &mut Noting::default(),
        &heads(&r),
        usize::MAX,
    );
    assert!(matches!(
        failed,
        Err(AdoptError::Log(TakeoverError::Quorum(_)))
    ));
}

#[test]
fn a_reader_of_this_nodes_own_log_closes_and_reads_every_epoch_but_this_processs_open_one() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    // This process restarted in place: a new process of `w` closed epoch
    // 1 and holds epoch 2 open.
    let log = oss_writer::log::quorum::QuorumLog::new(
        "w",
        "t/",
        Arc::clone(&r.rig.state) as Arc<dyn StateStore>,
        Box::new(FleetRef(Arc::clone(&r.rig.fleet))),
        Arc::clone(&r.rig.link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&r.rig.own))),
        roomy(),
    );
    assert_eq!(log.open_epoch(), Ok(2));
    // A third process of `w` opened epoch 3 and died.
    let ensembles = Ensembles::new(r.rig.state.as_ref(), "t/", "w").unwrap();
    let read = ensembles.read().unwrap();
    let fragment = read.epoch(2).unwrap().fragments[0].clone();
    ensembles.open(&read, [3; 16], fragment).unwrap();
    let own: OwnEpochs = {
        let read = ensembles.read().unwrap();
        let mine: Vec<[u8; 16]> = read
            .ensemble
            .epochs
            .iter()
            .map(|e| e.opener)
            .filter(|n| log.wrote(n))
            .collect();
        Box::new(move |n| mine.contains(n))
    };
    let t = NodeLogTakeover::quorum(source(&r).with_own(own));
    let mut got = Vec::new();
    t.for_each_record(&shard(1), |rec| {
        got.push(rec.id().to_owned());
        Ok::<(), TakeoverError>(())
    })
    .unwrap();
    assert_eq!(got, ["a"], "the closed epoch 1 is read");
    let read = ensembles.read().unwrap();
    assert_eq!(
        read.epoch(2).unwrap().state,
        EnsembleState::Open,
        "own: untouched"
    );
    assert_eq!(
        read.epoch(3).unwrap().state,
        EnsembleState::Closed(None),
        "another process's: closed"
    );
    // Sealing epoch 3 raised the replicas' floor past epoch 2, so this
    // process is fenced there and deposed at its next open, as a newer
    // process of its node id means.
    let Err(oss_writer::log::quorum::OpenRefusal::Terminal(_)) = ({
        let _ = log.append(2, 0, 0, &frame(0));
        log.open_epoch()
    }) else {
        panic!("deposed");
    };
}

fn roomy() -> oss_writer::log::quorum::QuorumConfig {
    oss_writer::log::quorum::QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        ..config()
    }
}

#[test]
fn a_kept_quorum_reader_drops_its_entries_once_a_take_ends() {
    let r = crig(roomy(), window(0));
    r.committer.commit(&shard(1), 1, &[rec("a", 1)]).unwrap();
    let preds = predecessors(&r);
    let take = |term| {
        let mut engine = Noting::default();
        adopt_from(
            &shard(1),
            &won(&r, 1, term),
            &preds,
            LogClass::Quorum,
            &mut engine,
            &heads(&r),
            usize::MAX,
        )
        .unwrap();
        assert_eq!(engine.0, ["a"]);
    };
    let calls = || {
        let reader = preds.of_class("w", LogClass::Quorum).unwrap().unwrap();
        reader.quorum_reads().unwrap().calls
    };
    take(2);
    let first = calls();
    assert!(first > 0);
    take(3);
    assert!(calls() > first, "the entry was read again, not kept");
}
