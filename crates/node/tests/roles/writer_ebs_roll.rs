//! docs/specs/ebs-quorum-roll R-d: after the writer rolls its quorum
//! epoch past a failing peer, the next publish pass publishes every shard
//! holding unpublished writes, whatever its refresh interval, so the
//! rolled epoch's two copies are relied on for about one publish.

// ARITH: test counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, MemState, S3Op, StateStore};
use oss_format::ShardKey;
use oss_node::quorum_peer::AfterRoll;
use oss_quorum_log::{
    FsDisk, QuorumReplica, ReadAnswer, ReadRange, Refusal as ReplicaRefusal, Run, RunAnswer, Sealed,
};
use oss_testkit::TempDir;
use oss_writer::log::quorum::{
    Candidate, LogPeer, OwnCopy, PeerError, Peers, QuorumConfig, QuorumLog,
};
use oss_writer::log::{CommitterConfig, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission};

use super::writer_ebs::{EBS, written};
use super::writer_opener::{Rig, create_with, rig_with, write_doc};

/// The highest entry each peer answered held, by node.
type Held = Arc<Mutex<HashMap<String, u64>>>;

/// Four replicas, `p-b` failing every call while `down`, noting in the
/// third field what each peer holds.
struct Replicas(HashMap<String, Arc<QuorumReplica>>, Arc<AtomicBool>, Held);

impl Replicas {
    fn reach(&self, node: &str) -> Result<&QuorumReplica, PeerError> {
        if node == "p-b" && self.1.load(Ordering::SeqCst) {
            return Err(PeerError::Failed("down".into()));
        }
        self.0.get(node).map(|r| &**r).ok_or(PeerError::Off)
    }
}

impl LogPeer for Replicas {
    fn incarnation(&self, node: &str) -> Result<[u8; 16], PeerError> {
        Ok(self.reach(node)?.incarnation())
    }

    fn append_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        let answer = self.reach(node)?.append_run(run);
        if let Some(through) = answer.through {
            let mut held = self.2.lock().unwrap_or_else(PoisonError::into_inner);
            let at = held.entry(node.to_owned()).or_default();
            *at = (*at).max(through);
        }
        Ok(answer)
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
        _: Option<[u8; 16]>,
        out: &mut Vec<u8>,
    ) -> Result<Result<ReadAnswer, ReplicaRefusal>, PeerError> {
        Ok(self.reach(node)?.read(range, out))
    }

    fn recover_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        Ok(self.reach(node)?.recover_run(run))
    }
}

/// `p-b` in zone b and `p-c` in zone c, so the first epoch takes both;
/// `p-d`, in zone b, once `down` (the replacement for `p-b`). node-1 is in
/// zone a.
struct Zones(Arc<AtomicBool>);

impl Peers for Zones {
    fn own_zone(&self) -> Option<String> {
        Some("a".into())
    }

    fn candidates(&self) -> Vec<Candidate> {
        let more = self.0.load(Ordering::SeqCst);
        [("p-b", "b"), ("p-c", "c"), ("p-d", "b")]
            .into_iter()
            .filter(|(node, _)| more || *node != "p-d")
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

const ROLL_AFTER: Duration = Duration::from_millis(50);

/// The quorum log's waits, rolling after `roll_after` (0: never).
fn rolls_after(roll_after: Duration) -> QuorumConfig {
    QuorumConfig {
        ack_timeout: Duration::from_secs(5),
        open_backoff: Duration::ZERO,
        roll_after,
        ..QuorumConfig::default()
    }
}

/// A quorum log committer for `node-1`, not rolling until it is set to
/// roll after [`ROLL_AFTER`] once `p-b` fails: a catch-up write for `p-c`
/// must not roll past it first.
fn rolling(r: &Rig, dir: &TempDir, down: &Arc<AtomicBool>, held: &Held) -> Arc<NodeLogCommitter> {
    let replicas: HashMap<String, Arc<QuorumReplica>> = ["node-1", "p-b", "p-c", "p-d"]
        .into_iter()
        .map(|node| {
            let disk = FsDisk::new(dir.path().join(node)).expect("disk");
            (
                node.to_owned(),
                Arc::new(QuorumReplica::open(Box::new(disk)).expect("opens")),
            )
        })
        .collect();
    let own = Own(Arc::clone(&replicas["node-1"]));
    let log = QuorumLog::new(
        "node-1",
        "",
        Arc::new(MemState::new(1 << 20)) as Arc<dyn StateStore>,
        Box::new(Zones(Arc::clone(down))),
        Arc::new(Replicas(replicas, Arc::clone(down), Arc::clone(held))),
        Box::new(own),
        rolls_after(Duration::ZERO),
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

/// What the writer's stats say of publishes after rolls.
fn after_roll(r: &Rig) -> AfterRoll {
    r.role
        .quorum_log_section_stats()
        .expect("quorum")
        .1
        .after_roll
}

/// The object-store and state requests `work` made.
fn requests(r: &Rig, work: impl FnOnce()) -> u64 {
    let meter = r.store.meter();
    let before: u64 = S3Op::ALL.iter().map(|op| meter.count(*op)).sum();
    work();
    S3Op::ALL.iter().map(|op| meter.count(*op)).sum::<u64>() - before
}

/// Waits until `p-c`, the peer left once `p-b` fails, holds every landed
/// entry. An append lands on the own copy and one peer; a peer whose run
/// is still out when a later append trims the log past it is lost to the
/// epoch, and once `p-b` fails no peer acks, so the roll this test is
/// about never comes. A peer is sent entries only by an append: while
/// `p-c` stays behind, another write to `durable` sends it what it lacks.
fn survivor_caught_up(r: &Rig, held: &Held) {
    let end = Instant::now() + Duration::from_secs(20);
    let mut nudges = 0u32;
    loop {
        let stats = r.role.quorum_log_stats().expect("quorum");
        assert_eq!(
            (stats.epochs_opened, stats.unknown, stats.rolled),
            (1, 0, 0),
            "{stats:?}"
        );
        let last = stats.landed.checked_sub(1).expect("landed");
        let wait = Instant::now() + Duration::from_millis(200);
        while Instant::now() < wait {
            let at = held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get("p-c")
                .copied();
            if at.is_some_and(|t| t >= last) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(Instant::now() < end, "p-c behind {last}: {stats:?}");
        nudges += 1;
        let id = format!("nudge-{nudges}");
        assert!(written(&write_doc(&r.role, "durable", &id, r#"{"n":0}"#)));
    }
}

/// Writes to `durable` until the quorum log rolled past the failing peer.
fn write_until_rolled(r: &Rig) {
    let end = Instant::now() + Duration::from_secs(20);
    let mut n = 10;
    while r.role.quorum_log_stats().expect("quorum").rolled == 0 {
        assert!(Instant::now() < end, "never rolled");
        n += 1;
        let got = write_doc(&r.role, "durable", &n.to_string(), r#"{"n":1}"#);
        assert!(
            written(&got),
            "write {n}: {got:?}; {:?}",
            r.role.quorum_log_stats()
        );
        std::thread::sleep(ROLL_AFTER / 2);
    }
}

fn fleet(on: bool) -> (Rig, TempDir, Arc<AtomicBool>) {
    let r = rig_with(true, None);
    let dir = TempDir::new("writer-ebs-roll");
    let down = Arc::new(AtomicBool::new(false));
    let held = Held::default();
    let committer = rolling(&r, &dir, &down, &held);
    assert!(r.role.with_quorum_log(Arc::clone(&committer)));
    r.role.set_publish_on_roll(on);
    create_with(&r, "durable", "u1", EBS);
    let never = br#"{"index.serverless.storage.mode":"ebs","index.refresh_interval":"-1"}"#;
    create_with(&r, "never", "u2", never);
    // On the S3 log: no entry of it is in a quorum epoch.
    create_with(&r, "plain", "u3", br#"{"index.refresh_interval":"-1"}"#);
    let doc = r#"{"n":1}"#;
    assert!(written(&write_doc(&r.role, "never", "1", doc)));
    assert!(written(&write_doc(&r.role, "durable", "1", doc)));
    assert!(written(&write_doc(&r.role, "plain", "1", doc)));
    // A shard's first write publishes at once.
    survivor_caught_up(&r, &held);
    assert!(r.role.publish_due().failed.is_empty());
    assert!(written(&write_doc(&r.role, "never", "2", doc)));
    assert!(written(&write_doc(&r.role, "durable", "2", doc)));
    assert!(written(&write_doc(&r.role, "plain", "2", doc)));
    // Before any roll a pass publishes nothing more (the clock is before
    // every shard's age) and asks nothing of a roll.
    survivor_caught_up(&r, &held);
    assert_eq!(
        requests(&r, || assert!(r.role.publish_due().failed.is_empty())),
        0
    );
    committer.set_quorum_config(rolls_after(ROLL_AFTER));
    down.store(true, Ordering::SeqCst);
    write_until_rolled(&r);
    (r, dir, down)
}

// docs/specs/ebs-quorum-roll AC-16
#[test]
fn a_roll_past_a_failing_peer_publishes_every_shard_with_unpublished_writes_once() {
    let (r, _dir, _down) = fleet(true);
    assert_eq!(
        after_roll(&r),
        AfterRoll::default(),
        "nothing before the pass"
    );
    let (never, plain) = (r.role.newest_commit("u2", 0), r.role.newest_commit("u3", 0));
    let made = requests(&r, || {
        let pass = r.role.publish_due();
        assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    });
    assert!(made > 0, "the two shards published");
    assert_ne!(
        r.role.newest_commit("u2", 0),
        never,
        "the refresh -1 shard published"
    );
    assert_eq!(
        r.role.newest_commit("u3", 0),
        plain,
        "an S3-log shard is not forced"
    );
    let seen = after_roll(&r);
    assert_eq!(
        (seen.forced, seen.published, seen.waiting),
        (2, 2, 0),
        "{seen:?}"
    );
    // The pass after notes again and finds nothing left.
    assert_eq!(
        requests(&r, || assert!(r.role.publish_due().failed.is_empty())),
        0
    );
    assert_eq!(after_roll(&r).forced, 2);
    // The refresh -1 shard publishes once, not at every pass after.
    assert!(written(&write_doc(&r.role, "never", "3", r#"{"n":3}"#)));
    assert_eq!(
        requests(&r, || assert!(r.role.publish_due().failed.is_empty())),
        0,
        "no roll since: nothing forced"
    );
    assert_eq!(after_roll(&r).forced, 2);
}

// docs/specs/ebs-quorum-roll AC-16
#[test]
fn with_the_setting_off_a_roll_publishes_nothing() {
    let (r, _dir, _down) = fleet(false);
    assert_eq!(
        requests(&r, || assert!(r.role.publish_due().failed.is_empty())),
        0
    );
    assert_eq!(after_roll(&r), AfterRoll::default());
    // Turned on after the roll: only a later roll forces.
    r.role.set_publish_on_roll(true);
    assert_eq!(
        requests(&r, || assert!(r.role.publish_due().failed.is_empty())),
        0
    );
    assert_eq!(after_roll(&r).forced, 0);
}
