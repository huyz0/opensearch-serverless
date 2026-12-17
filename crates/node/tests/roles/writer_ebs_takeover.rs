//! docs/specs/ebs-quorum-takeover (AC-8 at the role): a writer taking an
//! `ebs` shard from a dead writer closes that writer's open quorum log
//! epoch, replays what it logged and did not publish, and publishes it;
//! with no seal quorum the shard is not held and a later write tries again;
//! a take naming this node's previous process reads that process's epoch
//! and leaves this process's own open epoch open (D4).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{MemState, StateStore};
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::log_ensemble::Ensembles;
use oss_cluster::{LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_format::{IndexRecord, ShardHead, ShardKey};
use oss_node::quorum_peer::QuorumReaders;
use oss_node::writer::Takeover;
use oss_quorum_log::{
    FsDisk, QuorumReplica, ReadAnswer, ReadRange, Refusal as ReplicaRefusal, Run, RunAnswer, Sealed,
};
use oss_testkit::TempDir;
use oss_writer::bulk::ItemResult;
use oss_writer::log::quorum::{
    Candidate, LogPeer, OwnCopy, PeerError, Peers, QuorumConfig, QuorumLog,
};
use oss_writer::log::{CommitterConfig, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission};
use oss_writer::takeover::{HeadWriters, Predecessors};

use super::writer_takeover::{
    Cluster, Node, cluster, node_with, registered_term, seq, write, write_to,
};

/// The replicas and their zones: once node-1 dies, three zones still hold
/// one, as an `ebs` log needs.
const NODES: [(&str, &str); 4] = [("node-1", "a"), ("node-2", "b"), ("p-c", "c"), ("p-d", "a")];

/// The replicas of [`NODES`], called in process; a replica in `down` fails as a dead
/// node's transport does.
pub(super) struct Replicas {
    pub(super) replicas: HashMap<String, Arc<QuorumReplica>>,
    down: Mutex<HashSet<String>>,
}

impl Replicas {
    fn reach(&self, node: &str) -> Result<&QuorumReplica, PeerError> {
        if self.down.lock().expect("lock").contains(node) {
            return Err(PeerError::Failed("down".into()));
        }
        self.replicas.get(node).map(|r| &**r).ok_or(PeerError::Off)
    }

    pub(super) fn kill(&self, node: &str) {
        self.down.lock().expect("lock").insert(node.to_owned());
    }

    pub(super) fn revive(&self, node: &str) {
        self.down.lock().expect("lock").remove(node);
    }
}

impl LogPeer for Replicas {
    fn incarnation(&self, node: &str) -> Result<[u8; 16], PeerError> {
        Ok(self.reach(node)?.incarnation())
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

/// The others of [`NODES`] still up, each in its own zone, as live
/// leases advertise them.
struct Zones(&'static str, Arc<Replicas>);

impl Peers for Zones {
    fn own_zone(&self) -> Option<String> {
        NODES
            .iter()
            .find(|(n, _)| *n == self.0)
            .map(|(_, z)| (*z).to_owned())
    }

    fn candidates(&self) -> Vec<Candidate> {
        NODES
            .iter()
            .filter(|(n, _)| *n != self.0 && !self.1.down.lock().expect("lock").contains(*n))
            .map(|(n, z)| Candidate {
                node_id: (*n).into(),
                zone: (*z).into(),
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

/// The register and replicas every node of a test shares.
pub(super) struct Quorum {
    pub(super) state: Arc<dyn StateStore>,
    pub(super) replicas: Arc<Replicas>,
    /// Quorum readers made by the factories [`give_quorum_log`] installs.
    made: Arc<AtomicUsize>,
    _dir: TempDir,
}

pub(super) fn quorum() -> Quorum {
    let dir = TempDir::new("writer-ebs-takeover");
    let replicas = NODES
        .iter()
        .map(|(node, _)| {
            let disk = FsDisk::new(dir.path().join(node)).expect("disk");
            let replica = QuorumReplica::open(Box::new(disk)).expect("opens");
            ((*node).to_owned(), Arc::new(replica))
        })
        .collect();
    Quorum {
        state: Arc::new(MemState::new(1 << 20)),
        replicas: Arc::new(Replicas {
            replicas,
            down: Mutex::new(HashSet::new()),
        }),
        made: Arc::new(AtomicUsize::new(0)),
        _dir: dir,
    }
}

/// Gives `node`'s role a quorum log committer over `q`, and its takeover's
/// `predecessors`, if any, the node's quorum readers over the same.
pub(super) fn give_quorum_log(
    c: &Cluster,
    q: &Quorum,
    node: &'static str,
    role: &Node,
    predecessors: Option<&Predecessors>,
) -> Arc<NodeLogCommitter> {
    let log = QuorumLog::new(
        node,
        "",
        Arc::clone(&q.state),
        Box::new(Zones(node, Arc::clone(&q.replicas))),
        Arc::clone(&q.replicas) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&q.replicas.replicas[node]))),
        QuorumConfig {
            ack_timeout: Duration::from_secs(5),
            open_backoff: Duration::ZERO,
            ..QuorumConfig::default()
        },
    );
    let names = NodeLogStore::new(c.store.clone(), "", node).expect("names");
    let committer = Arc::new(NodeLogCommitter::quorum(
        names,
        log,
        Box::new(Admit),
        CommitterConfig {
            window: Duration::ZERO,
            ..CommitterConfig::default()
        },
    ));
    if let Some(predecessors) = predecessors {
        let readers = QuorumReaders::new(
            (node, ""),
            Arc::clone(&q.state),
            Arc::clone(&q.replicas) as Arc<dyn LogPeer>,
            Arc::clone(&committer),
            Arc::new(|| Duration::from_secs(2)),
        )
        .factory();
        let made = Arc::clone(&q.made);
        assert!(predecessors.install_quorum(Box::new(move |writer| {
            made.fetch_add(1, Ordering::SeqCst);
            readers(writer)
        })));
        assert!(
            !predecessors.install_quorum(Box::new(|_| Ok(None))),
            "the first factory stays"
        );
    }
    assert!(role.role.with_quorum_log(Arc::clone(&committer)));
    committer
}

/// A takeover whose predecessors read no S3 log and get their quorum
/// readers from [`give_quorum_log`].
pub(super) fn takeover(c: &Cluster) -> (Takeover, Arc<Predecessors>) {
    let predecessors = Arc::new(Predecessors::new(Box::new(|_| {
        panic!("an ebs shard reads no S3 log")
    })));
    let takeover = Takeover {
        predecessors: Arc::clone(&predecessors),
        heads: HeadWriters::new(c.store.clone(), ""),
        max_buffer_bytes: 1 << 20,
    };
    (takeover, predecessors)
}

pub(super) fn create_ebs(c: &Cluster, name: &str, uuid: &str) {
    let mut record = IndexRecord::new(name, uuid, 1);
    record.settings = br#"{"index.serverless.storage.mode":"ebs"}"#;
    record.mapping = Some(std::borrow::Cow::Borrowed(
        r#"{"properties":{"n":{"type":"integer"}}}"#,
    ));
    c.descriptors
        .create(&record, 1, &mut vec![0u8; 1 << 16])
        .expect("created");
}

/// node-1 logs `a` and `b` to its quorum log, publishes neither, and dies.
pub(super) fn first_writer(c: &Cluster, q: &Quorum) -> Node {
    create_ebs(c, "logs", "u1");
    let one = node_with(c, "node-1", 1, false, None, None);
    give_quorum_log(c, q, "node-1", &one, None);
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(seq(&write(&one.role, "b")), 1);
    q.replicas.kill("node-1");
    one
}

/// Shard 0 of `logs`'s head.
pub(super) fn head_of(c: &Cluster) -> ShardHead {
    let membership = Membership::new(
        c.store.clone(),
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
        c.store.clone(),
        "",
        Arc::new(SystemClock),
        0,
        Arc::new(LivenessOracle::new(Arc::new(membership))),
    )
    .expect("heads")
    .read("logs", 0)
    .expect("reads")
    .expect("a head")
}

/// The state of each epoch node-1's register lists.
fn node_one_epochs(q: &Quorum) -> Vec<String> {
    epochs_of(q, "node-1")
}

/// The state of each epoch `node`'s register lists.
pub(super) fn epochs_of(q: &Quorum, node: &str) -> Vec<String> {
    let ensembles = Ensembles::new(&*q.state, "", node).expect("names");
    let read = ensembles.read().expect("reads");
    read.ensemble
        .epochs
        .iter()
        .map(|e| format!("{}:{:?}", e.epoch, e.state))
        .collect()
}

#[test]
fn a_successor_closes_the_dead_writers_epoch_and_replays_what_it_logged() {
    let c = cluster();
    let q = quorum();
    let _one = first_writer(&c, &q);
    let (taking, predecessors) = takeover(&c);
    let two = node_with(&c, "node-2", 2, true, Some(taking), None);
    give_quorum_log(&c, &q, "node-2", &two, Some(&predecessors));
    let next = write(&two.role, "c");
    assert_eq!(seq(&next), 2, "after a and b, replayed from the quorum log");
    assert_eq!(
        registered_term(&c),
        2,
        "a and b were published under the new term"
    );
    assert_eq!(
        q.made.load(Ordering::SeqCst),
        1,
        "one reader of node-1's log"
    );
    let epochs = node_one_epochs(&q);
    assert!(
        epochs.iter().all(|e| e.contains("Closed")),
        "node-1's epoch was closed: {epochs:?}"
    );
}

#[test]
fn a_successor_without_a_seal_quorum_holds_nothing_and_tries_again() {
    let c = cluster();
    let q = quorum();
    let _one = first_writer(&c, &q);
    let (taking, predecessors) = takeover(&c);
    let two = node_with(&c, "node-2", 2, true, Some(taking), None);
    give_quorum_log(&c, &q, "node-2", &two, Some(&predecessors));
    // Only node-2's own replica answers: node-1's epoch cannot be sealed.
    q.replicas.kill("p-c");
    q.replicas.kill("p-d");
    match write(&two.role, "c") {
        ItemResult::Failed { status, error } => {
            assert_eq!(status, 503, "{error:?}");
            assert!(format!("{error:?}").contains("seal"), "{error:?}");
        }
        other => panic!("{other:?}"),
    }
    let epochs = node_one_epochs(&q);
    assert!(
        epochs.iter().any(|e| e.contains("Open")),
        "node-1's epoch is left open: {epochs:?}"
    );
    let head = head_of(&c);
    assert_eq!(
        head.writers,
        ["node-1"],
        "the failed take named node-1 only"
    );
    q.replicas.revive("p-c");
    q.replicas.revive("p-d");
    assert_eq!(seq(&write(&two.role, "d")), 2, "replayed on the next try");
    assert_eq!(
        registered_term(&c),
        3,
        "published at the term of the second take"
    );
    let head = head_of(&c);
    assert!(
        head.writers.is_empty(),
        "the replayed writers cleared: {head:?}"
    );
    // node-1's reader, kept from the failed take, and node-2's own: the
    // second take named node-2 too.
    assert_eq!(q.made.load(Ordering::SeqCst), 2);
}

#[test]
fn a_take_naming_this_nodes_previous_process_leaves_this_processs_epoch_open() {
    let c = cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    create_ebs(&c, "other", "u2");
    // node-2's previous process logs `a` and `b` and is gone.
    let old = node_with(&c, "node-2@old", 1, false, None, None);
    give_quorum_log(&c, &q, "node-2", &old, None);
    assert_eq!(seq(&write(&old.role, "a")), 0);
    assert_eq!(seq(&write(&old.role, "b")), 1);
    drop(old);
    // This process writes another shard first: its own epoch is open.
    let (taking, predecessors) = takeover(&c);
    let two = node_with(&c, "node-2", 2, true, Some(taking), None);
    let own = give_quorum_log(&c, &q, "node-2", &two, Some(&predecessors));
    assert_eq!(seq(&write_to(&two.role, "other", "x")), 0);
    let before = own.quorum_stats().expect("stats");
    assert_eq!(before.epochs_opened, 1);
    // The take names node-2 and replays its previous process's epoch.
    assert_eq!(seq(&write(&two.role, "c")), 2, "after a and b");
    let epochs = epochs_of(&q, "node-2");
    assert!(
        epochs.iter().any(|e| e.starts_with("1:Closed")),
        "the previous process's epoch is closed: {epochs:?}"
    );
    assert!(
        epochs.iter().any(|e| e.contains("Open")),
        "this process's epoch is left open: {epochs:?}"
    );
    assert_eq!(seq(&write_to(&two.role, "other", "y")), 1);
    let after = own.quorum_stats().expect("stats");
    assert_eq!(after.epochs_opened, 1, "still writing in its first epoch");
    assert!(!after.terminal);
}

/// A lease of node `id`, naming the `ebs` capability when `ebs`.
fn lease(id: &str, ebs: bool) -> oss_format::NodeLease {
    let mut lease = oss_format::NodeLease::new(id, "e", "a", 0);
    lease.version = Some("old".to_owned());
    lease.caps.ebs = ebs;
    lease
}

/// The GETs `c`'s store has served.
fn gets(c: &Cluster) -> u64 {
    use oss_blob::{BlobStore, S3Op};
    c.store
        .meter()
        .count(S3Op::Get)
        .saturating_add(c.store.meter().count(S3Op::GetRange))
}

/// node-2 over `c` with a quorum log, and the fleet it judges.
fn preparer(c: &Cluster, q: &Quorum) -> (Node, Arc<oss_node::writer::LiveLeases>) {
    let two = node_with(c, "node-2", 1, false, None, None);
    give_quorum_log(c, q, "node-2", &two, None);
    let fleet = Arc::new(oss_node::writer::LiveLeases::default());
    fleet.set(vec![lease("node-2", true), lease("node-old", false)].into());
    assert!(two.role.with_ebs_fleet(Arc::clone(&fleet)));
    (two, fleet)
}

/// docs/specs/ebs-accept AC-2: a hand-over of an `ebs` shard is refused
/// before the old holder lets go while a live node's build does not serve
/// `ebs` indices, even when the new owner has never seen the index (one
/// descriptor read), and prepared once every live node does, reading
/// nothing.
#[test]
fn a_hand_over_prepare_of_an_ebs_shard_is_refused_while_an_old_build_is_alive() {
    let c = cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    let (two, fleet) = preparer(&c, &q);
    // This node keeps no index cache: the prepare reads the index while
    // an old build is alive.
    let before = gets(&c);
    let refused = two
        .role
        .prepare(("logs", "u1"), 0, 1, 1)
        .expect_err("an old build is alive");
    assert!(
        refused.contains("node [node-old]") && refused.contains("does not serve ebs"),
        "{refused}"
    );
    assert!(gets(&c) > before, "the index was read");
    fleet.set(vec![lease("node-2", true)].into());
    let before = gets(&c);
    two.role
        .prepare(("logs", "u1"), 0, 1, 1)
        .expect("prepared once the old build is gone");
    assert_eq!(
        gets(&c),
        before,
        "no index read with every build serving ebs"
    );
}

/// A prepare whose index read fails, or names another incarnation, while
/// an old build is alive is refused: the hand-over's open would not check.
#[test]
fn a_hand_over_prepare_of_an_unreadable_index_is_refused_while_an_old_build_is_alive() {
    let c = cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    let (two, _fleet) = preparer(&c, &q);
    c.store.fail_next(oss_blob::S3Op::Get, 8);
    let refused = two
        .role
        .prepare(("logs", "u1"), 0, 1, 1)
        .expect_err("the index could not be read");
    assert!(
        refused.contains("could not be read while node [node-old]"),
        "{refused}"
    );
    let refused = two
        .role
        .prepare(("logs", "u0"), 0, 1, 1)
        .expect_err("another incarnation");
    assert!(refused.contains("could not be read"), "{refused}");
}
