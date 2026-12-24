//! docs/specs/ebs-quorum-writer: a writer stages the shards of
//! `ebs` indices in its quorum log committer and every other shard in its
//! S3 log; an `ebs` shard does not open on a node writing no quorum log,
//! is taken back with entries of this process unpublished only naming this
//! node, and does not
//! split (its takeover: writer_ebs_takeover.rs).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use oss_blob::{BlobStore, MemState, S3Op, StateStore};
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_format::ShardKey;
use oss_meta::DeleteMode;
use oss_node::writer::{Fate, SplitContext};
use oss_quorum_log::{
    FsDisk, QuorumReplica, ReadAnswer, ReadRange, Refusal as ReplicaRefusal, Run, RunAnswer, Sealed,
};
use oss_testkit::TempDir;
use oss_writer::bulk::{IndexInfo, ItemResult};
use oss_writer::log::quorum::{
    Candidate, LogPeer, OwnCopy, PeerError, Peers, QuorumConfig, QuorumLog,
};
use oss_writer::log::{CommitterConfig, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission};

use super::writer_opener::{Rig, create_with, failed, rig_with, write_doc};

pub(super) const EBS: &[u8] = br#"{"index.serverless.storage.mode":"ebs"}"#;

/// Three replicas in three zones, called in process; the peers answer
/// appends after `delay`, and fail them while not `answering`.
struct Replicas(
    HashMap<String, Arc<QuorumReplica>>,
    Duration,
    Arc<AtomicBool>,
);

impl LogPeer for Replicas {
    fn incarnation(&self, node: &str) -> Result<[u8; 16], PeerError> {
        self.0
            .get(node)
            .map(|r| r.incarnation())
            .ok_or(PeerError::Off)
    }

    fn append_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        Ok(self.reach(node)?.append_run(run))
    }

    fn seal(
        &self,
        node: &str,
        writer: &str,
        epoch: u64,
    ) -> Result<Result<Sealed, ReplicaRefusal>, PeerError> {
        Ok(self.reach(node)?.seal(writer, epoch))
    }

    fn read(
        &self,
        node: &str,
        range: &ReadRange<'_>,
        incarnation: Option<[u8; 16]>,
        out: &mut Vec<u8>,
    ) -> Result<Result<ReadAnswer, ReplicaRefusal>, PeerError> {
        let replica = self.reach(node)?;
        if incarnation.is_some_and(|id| id != replica.incarnation()) {
            return Ok(Err(ReplicaRefusal::WrongIncarnation));
        }
        Ok(replica.read(range, out))
    }

    fn recover_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        Ok(self.reach(node)?.recover_run(run))
    }
}

impl Replicas {
    /// The replica of `node` as the transport would reach it: peers other
    /// than node-1 fail while down and answer after the delay.
    fn reach(&self, node: &str) -> Result<&QuorumReplica, PeerError> {
        if node != "node-1" {
            if !self.2.load(Ordering::SeqCst) {
                return Err(PeerError::Failed("down".into()));
            }
            std::thread::sleep(self.1);
        }
        self.0.get(node).map(|r| &**r).ok_or(PeerError::Off)
    }
}

/// The peers' zones, while `up`.
struct Zones(Arc<AtomicBool>);

impl Peers for Zones {
    fn own_zone(&self) -> Option<String> {
        Some("a".into())
    }

    fn candidates(&self) -> Vec<Candidate> {
        if !self.0.load(Ordering::SeqCst) {
            return Vec::new();
        }
        [("p-b", "b"), ("p-c", "c")]
            .into_iter()
            .map(|(node_id, zone)| Candidate {
                node_id: node_id.into(),
                zone: zone.into(),
            })
            .collect()
    }
}

struct Own(Arc<QuorumReplica>);

impl OwnCopy for Own {
    fn replica(&self) -> Option<Arc<QuorumReplica>> {
        Some(Arc::clone(&self.0))
    }
}

struct Admit;

impl ShardAdmission for Admit {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

/// A quorum log committer for `node-1`, its replicas in `dir`.
pub(super) fn quorum(r: &Rig, dir: &TempDir) -> Arc<NodeLogCommitter> {
    quorum_slow(r, dir, Duration::ZERO)
}

/// [`quorum`], its peers answering after `delay`.
fn quorum_slow(r: &Rig, dir: &TempDir, delay: Duration) -> Arc<NodeLogCommitter> {
    let up = Arc::new(AtomicBool::new(true));
    quorum_with(r, dir, delay, (Arc::clone(&up), up))
}

/// [`quorum_slow`], its peers seen only while `up` and answering appends
/// only while `answering`.
fn quorum_with(
    r: &Rig,
    dir: &TempDir,
    delay: Duration,
    (up, answering): (Arc<AtomicBool>, Arc<AtomicBool>),
) -> Arc<NodeLogCommitter> {
    let replicas: HashMap<String, Arc<QuorumReplica>> = ["node-1", "p-b", "p-c"]
        .into_iter()
        .map(|node| {
            let disk = FsDisk::new(dir.path().join(node)).expect("disk");
            let replica = QuorumReplica::open(Box::new(disk)).expect("opens");
            (node.to_owned(), Arc::new(replica))
        })
        .collect();
    let own = Own(Arc::clone(&replicas["node-1"]));
    let log = QuorumLog::new(
        "node-1",
        "",
        Arc::new(MemState::new(1 << 20)) as Arc<dyn StateStore>,
        Box::new(Zones(up)),
        Arc::new(Replicas(replicas, delay, answering)),
        Box::new(own),
        QuorumConfig {
            ack_timeout: Duration::from_secs(5),
            open_backoff: Duration::ZERO,
            ..QuorumConfig::default()
        },
    );
    let store: Arc<dyn BlobStore> = r.store.clone();
    let names = NodeLogStore::new(store, "", "node-1").expect("names");
    Arc::new(NodeLogCommitter::quorum(
        names,
        log,
        Box::new(Admit),
        CommitterConfig {
            window: Duration::ZERO,
            ..CommitterConfig::default()
        },
    ))
}

/// The S3 log entry `node-1` wrote at `ordinal` of its first epoch.
fn s3_entry(r: &Rig, ordinal: u64) -> bool {
    let store: Arc<dyn BlobStore> = r.store.clone();
    let log = NodeLogStore::new(store, "", "node-1").expect("names");
    log.read_entry(1, ordinal).expect("reads").is_some()
}

pub(super) fn written(result: &ItemResult) -> bool {
    matches!(result, ItemResult::Written { .. })
}

#[test]
fn ebs_writes_land_on_the_quorum_log_and_hybrid_ones_on_the_s3_log() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs");
    assert!(r.role.with_quorum_log(quorum(&r, &dir)));
    create_with(&r, "durable", "u1", EBS);
    create_with(&r, "plain", "u2", b"{}");
    assert!(written(&write_doc(&r.role, "durable", "1", r#"{"n":1}"#)));
    let stats = r.role.quorum_log_stats().expect("a quorum log");
    assert_eq!((stats.epochs_opened, stats.landed), (1, 1));
    assert!(!s3_entry(&r, 0), "nothing in the S3 log");
    assert!(written(&write_doc(&r.role, "plain", "1", r#"{"n":1}"#)));
    assert!(s3_entry(&r, 0), "the hybrid write is in the S3 log");
    assert_eq!(r.role.quorum_log_stats().expect("stats").landed, 1);
}

/// The metered requests of each kind a hybrid write makes on a fresh
/// writer, with the quorum log committer installed or not.
fn hybrid_write_requests(with_quorum: bool) -> Vec<u64> {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-meter");
    if with_quorum {
        assert!(r.role.with_quorum_log(quorum(&r, &dir)));
    }
    create_with(&r, "plain", "u2", b"{}");
    let count = || -> Vec<u64> {
        S3Op::ALL
            .iter()
            .map(|op| r.store.meter().count(*op))
            .collect()
    };
    let before = count();
    assert!(written(&write_doc(&r.role, "plain", "1", r#"{"n":1}"#)));
    count()
        .iter()
        .zip(before)
        .map(|(a, b)| a.saturating_sub(b))
        .collect()
}

#[test]
fn a_hybrid_write_makes_the_same_requests_with_or_without_the_quorum_log() {
    let off = hybrid_write_requests(false);
    assert!(off.iter().sum::<u64>() > 0, "metered: {off:?}");
    assert_eq!(
        hybrid_write_requests(true),
        off,
        "per kind, {:?}",
        S3Op::ALL
    );
}

#[test]
fn a_shard_whose_write_logged_nothing_reopens_under_its_own_head() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-reopen");
    let up = Arc::new(AtomicBool::new(false));
    assert!(r.role.with_quorum_log(quorum_with(
        &r,
        &dir,
        Duration::ZERO,
        (Arc::clone(&up), Arc::new(AtomicBool::new(true)))
    )));
    create_with(&r, "durable", "u1", EBS);
    // No peer yet: the epoch does not open, nothing is logged, the shard
    // is let go.
    let (status, reason) = failed(&write_doc(&r.role, "durable", "1", r#"{"n":1}"#));
    assert_eq!(status, 503, "{reason}");
    let before = r.heads.read("durable", 0).expect("reads").expect("a head");
    up.store(true, Ordering::SeqCst);
    assert!(written(&write_doc(&r.role, "durable", "2", r#"{"n":1}"#)));
    let after = r.heads.read("durable", 0).expect("reads").expect("a head");
    assert_eq!(
        after.term,
        before.term.saturating_add(1),
        "taken back at the next term"
    );
    assert!(after.writers.is_empty(), "naming nobody: {after:?}");
}

#[test]
fn a_shard_with_unpublished_entries_is_not_taken_back_unnamed() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-unpublished");
    let answering = Arc::new(AtomicBool::new(true));
    let up = (Arc::new(AtomicBool::new(true)), Arc::clone(&answering));
    assert!(
        r.role
            .with_quorum_log(quorum_with(&r, &dir, Duration::ZERO, up))
    );
    create_with(&r, "durable", "u1", EBS);
    assert!(written(&write_doc(&r.role, "durable", "1", r#"{"n":1}"#)));
    // The peers stop answering: the next write may have landed on the own
    // copy only, the shard is let go with entries unpublished.
    answering.store(false, Ordering::SeqCst);
    let (status, reason) = failed(&write_doc(&r.role, "durable", "2", r#"{"n":2}"#));
    assert_eq!(status, 503, "{reason}");
    let before = r.heads.read("durable", 0).expect("reads").expect("a head");
    answering.store(true, Ordering::SeqCst);
    // Taken naming this node to replay it (docs/specs/ebs-own-reopen); this rig cannot.
    let (status, reason) = failed(&write_doc(&r.role, "durable", "3", r#"{"n":3}"#));
    assert_eq!(status, 503, "{reason}");
    let after = r.heads.read("durable", 0).expect("reads").expect("a head");
    assert_eq!(after.term, before.term.saturating_add(1), "{after:?}");
    assert_eq!(after.writers, ["node-1"], "never unnamed: {after:?}");
}

#[test]
fn an_ebs_shard_does_not_open_on_a_node_writing_no_quorum_log() {
    let r = rig_with(true, None);
    create_with(&r, "durable", "u1", EBS);
    // An unknown mode is not hybrid either: it fails closed.
    create_with(
        &r,
        "odd",
        "u3",
        br#"{"index.serverless.storage.mode":"tape"}"#,
    );
    for index in ["durable", "odd"] {
        let (status, reason) = failed(&write_doc(&r.role, index, "1", r#"{"n":1}"#));
        assert_eq!(status, 503, "{reason}");
        assert!(reason.contains("ebs storage mode"), "{reason}");
        assert!(reason.contains("quorum write log"), "{reason}");
        assert_eq!(
            r.heads.read(index, 0).expect("reads"),
            None,
            "no head taken"
        );
    }
    assert!(r.role.quorum_log_stats().is_none());
    create_with(&r, "plain", "u2", b"{}");
    assert!(written(&write_doc(&r.role, "plain", "1", r#"{"n":1}"#)));
}

#[test]
fn an_ebs_write_goes_to_a_live_holder_whose_head_claim_lapsed() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-live");
    assert!(r.role.with_quorum_log(quorum(&r, &dir)));
    create_with(&r, "durable", "u1", EBS);
    // node-2 is live (the rig enrolled it); its claim in the head lapsed at once.
    lapsed_heads(&r)
        .acquire("durable", 0, "node-2", "e2", Some("u1"))
        .expect("acquires");
    let before = r.heads.read("durable", 0).expect("reads").expect("a head");
    assert!(written(&write_doc(&r.role, "durable", "1", r#"{"n":1}"#)));
    assert_eq!(*r.forwards.sent.lock().expect("lock"), ["node-2"]);
    let after = r.heads.read("durable", 0).expect("reads").expect("a head");
    assert_eq!(after, before, "not taken");
}

/// The rig's heads, with claims that lapse the moment they are made.
fn lapsed_heads(r: &Rig) -> ShardHeadStore {
    let membership = Membership::new(
        r.store.clone(),
        "",
        Arc::new(SystemClock),
        LeaseConfig {
            ttl_millis: 30_000,
            max_members: 16,
            conditional_deletes: false,
        },
    )
    .expect("membership");
    ShardHeadStore::new(
        r.store.clone(),
        "",
        Arc::new(SystemClock),
        0,
        Arc::new(LivenessOracle::new(Arc::new(membership))),
    )
    .expect("heads")
}

#[test]
fn the_quorum_logs_waits_follow_what_the_role_is_given() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-waits");
    // Peers answer after a second: within the five-second wait it starts with.
    assert!(
        r.role
            .with_quorum_log(quorum_slow(&r, &dir, Duration::from_secs(1)))
    );
    create_with(&r, "durable", "u1", EBS);
    assert!(written(&write_doc(&r.role, "durable", "1", r#"{"n":1}"#)));
    r.role.set_quorum_log_config(QuorumConfig {
        ack_timeout: Duration::from_millis(200),
        ..QuorumConfig::default()
    });
    let began = std::time::Instant::now();
    let (status, reason) = failed(&write_doc(&r.role, "durable", "2", r#"{"n":1}"#));
    assert!(began.elapsed() < Duration::from_millis(900), "{reason}");
    assert_eq!(status, 503, "{reason}");
    assert_eq!(r.role.quorum_log_stats().expect("stats").unknown, 1);
}

#[test]
fn an_ebs_unit_does_not_split() {
    let r = rig_with(true, None);
    let pair: (_, Arc<dyn BlobStore>) = (&Default::default(), r.store.clone());
    let ctx = SplitContext::new(pair, "", DeleteMode::Tombstone, "node-1", 0).expect("context");
    let index = IndexInfo {
        quorum_logged: true,
        ..super::writer_role::info("durable", 1)
    };
    let refused = r
        .role
        .split_unit(&ctx, &index, 0)
        .map(|_| ())
        .expect_err("refused");
    assert!(refused.contains("do not split"), "{refused}");
}

#[test]
fn the_role_takes_one_quorum_log_committer_and_never_an_s3_one() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-once");
    let store: Arc<dyn BlobStore> = r.store.clone();
    let s3 = Arc::new(NodeLogCommitter::new(
        NodeLogStore::new(store, "", "node-1").expect("names"),
        1,
        Box::new(NoLease),
        Box::new(Admit),
        CommitterConfig::default(),
    ));
    assert!(!r.role.with_quorum_log(s3), "an S3 committer");
    assert!(r.role.with_quorum_log(quorum(&r, &dir)));
    let other = TempDir::new("writer-ebs-twice");
    assert!(!r.role.with_quorum_log(quorum(&r, &other)), "a second one");
}

struct NoLease;

impl oss_writer::log::EpochLease for NoLease {
    fn record(&self, _: &[oss_format::NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

// docs/specs/ebs-accept EA-iii design D4
#[test]
fn an_index_on_node_disks_naming_a_shared_bucket_is_refused_before_any_head() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-bucket");
    assert!(r.role.with_quorum_log(quorum(&r, &dir)));
    let mut record = oss_format::IndexRecord::new("pooled", "u9", 1);
    record.settings = EBS;
    record.bucket = Some("s02-1".into());
    r.descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
    let (_, reason) = failed(&write_doc(&r.role, "pooled", "1", r#"{"n":1}"#));
    assert!(reason.contains("names a shared bucket"), "{reason}");
    assert_eq!(
        r.heads.read("pooled", 0).expect("reads"),
        None,
        "no head taken"
    );
}

// docs/specs/ebs-accept EA-vi design G
#[test]
fn a_released_shards_log_runs_end_only_when_its_look_says_so() {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-released");
    let answering = Arc::new(AtomicBool::new(true));
    let up = (Arc::new(AtomicBool::new(true)), Arc::clone(&answering));
    let committer = quorum_with(&r, &dir, Duration::ZERO, up);
    assert!(r.role.with_quorum_log(Arc::clone(&committer)));
    create_with(&r, "durable", "u1", EBS);
    assert!(written(&write_doc(&r.role, "durable", "1", r#"{"n":1}"#)));
    answering.store(false, Ordering::SeqCst);
    let (status, reason) = failed(&write_doc(&r.role, "durable", "2", r#"{"n":2}"#));
    assert_eq!(status, 503, "{reason}");
    let key = ShardKey::new("u1", 0, None::<&str>);
    assert!(committer.last_position(&key).is_some(), "runs unpublished");
    assert_eq!(r.role.released_stats().waiting, 1, "the release is tracked");
    let done = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&done);
    assert!(
        r.role
            .set_released_look(Box::new(move |name, uuid, shard, term| {
                assert_eq!((name, uuid, shard), ("durable", "u1", 0));
                assert!(
                    term > 0 && term < i64::MAX,
                    "the term written under: {term}"
                );
                [Fate::Wait, Fate::Done][usize::from(seen.load(Ordering::SeqCst))]
            }))
    );
    assert_eq!(r.role.released_pass(), 0);
    assert!(
        committer.last_position(&key).is_some(),
        "kept while waiting"
    );
    done.store(true, Ordering::SeqCst);
    let later = std::time::Instant::now() + Duration::from_secs(2);
    assert_eq!(r.role.released_pass_at(later), 1);
    assert_eq!(committer.last_position(&key), None, "marked published");
    let stats = r.role.released_stats();
    assert_eq!((stats.waiting, stats.done), (0, 1));
}
