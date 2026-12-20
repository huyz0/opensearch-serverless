//! The quorum log tests' rig: three replicas and a spare in temporary
//! directories, a peer link with faults, a fleet and a register.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::state::{MeteredState, StateCounts};
use oss_blob::{MemState, StateStore};
use oss_cluster::log_ensemble::Ensembles;
use oss_quorum_log::{
    Disk, DiskFile, FsDisk, QuorumReplica, ReadAnswer, ReadRange, Refusal, Run, RunAnswer, Sealed,
};
use oss_testkit::TempDir;
use oss_writer::log::quorum::{
    Candidate, LogPeer, OwnCopy, PeerError, Peers, QuorumConfig, QuorumLog,
};

mod jitter;
mod settle;
mod stalling;
mod wire;

pub(super) use jitter::{exponential as jitter_exponential, uniform as jitter_uniform};
pub(super) use settle::{seals_reach, settle};
use stalling::Stalling;
pub(super) use wire::{Kind, Wire};

/// How a peer answers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mode {
    Up,
    /// Answers a failed call at once.
    Down,
    /// Answers that it runs no replica.
    Off,
    /// Answers as `Up` after a wait.
    Slow(Duration),
    /// Answers as `Up` after a seeded exponential wait of this mean.
    Jittered(Duration),
}

#[derive(Default)]
pub(super) struct Link {
    pub(super) replicas: Mutex<HashMap<String, Arc<QuorumReplica>>>,
    pub(super) modes: Mutex<HashMap<String, Mode>>,
    pub(super) runs: AtomicU64,
    pub(super) runs_to: Mutex<HashMap<String, u64>>,
    /// Nodes whose reads fail while their other calls answer.
    pub(super) failing_reads: Mutex<HashSet<String>>,
    /// Nodes whose recovered runs fail while their other calls answer.
    pub(super) failing_recovers: Mutex<HashSet<String>>,
    /// Seal, read and recover calls made, in that order.
    pub(super) calls: [AtomicU64; 3],
    /// Called before each seal reaches its replica, holding this lock: a
    /// hook's seal blocks the others until it returns.
    pub(super) on_seal: Mutex<Option<SealHook>>,
    /// Changes a seal answer on its way back, as a faulty peer would.
    pub(super) edit_seal: Mutex<Option<SealEdit>>,
    /// Changes a read answer on its way back, as a faulty peer would.
    pub(super) edit_read: Mutex<Option<ReadEdit>>,
    /// Called before each recovered run reaches its replica, with no lock
    /// held: the hook may close the epoch itself.
    pub(super) on_recover: Mutex<Option<RecoverHook>>,
    /// Read calls made to each node.
    pub(super) reads_to: Mutex<HashMap<String, u64>>,
    /// The first ordinal each read call asked for, in order.
    pub(super) read_froms: Mutex<Vec<u64>>,
    /// Entry bytes of recovered runs that reached a replica.
    pub(super) recovered_bytes: AtomicU64,
    /// When set, each answered call is also encoded as the transport
    /// would send it and its bytes counted.
    pub(super) wire: Mutex<Option<Arc<Wire>>>,
}
pub(super) type RecoverHook = Arc<dyn Fn(&str) + Send + Sync>;

pub(super) type ReadEdit = Box<dyn Fn(&str, &mut ReadAnswer) + Send + Sync>;

/// A call before a node's seal.
pub(super) type SealHook = Box<dyn Fn(&str) + Send + Sync>;

/// A change to a node's seal answer.
pub(super) type SealEdit = Box<dyn Fn(&str, &mut Sealed) + Send + Sync>;

impl Link {
    pub(super) fn mode(&self, node: &str) -> Mode {
        *self.modes.lock().unwrap().get(node).unwrap_or(&Mode::Up)
    }

    pub(super) fn set(&self, node: &str, mode: Mode) {
        self.modes.lock().unwrap().insert(node.to_owned(), mode);
    }

    /// Runs sent to `node`.
    pub(super) fn runs_to(&self, node: &str) -> u64 {
        *self.runs_to.lock().unwrap().get(node).unwrap_or(&0)
    }

    /// Puts a fresh replica, with its own incarnation, in `node`'s place.
    pub(super) fn replace(&self, node: &str, dir: &std::path::Path) -> Arc<QuorumReplica> {
        let disk = FsDisk::new(dir.join(format!("{node}-again"))).unwrap();
        let replica = Arc::new(QuorumReplica::open(Box::new(disk)).unwrap());
        self.replicas
            .lock()
            .unwrap()
            .insert(node.to_owned(), Arc::clone(&replica));
        replica
    }

    pub(super) fn replica(&self, node: &str) -> Arc<QuorumReplica> {
        Arc::clone(self.replicas.lock().unwrap().get(node).unwrap())
    }
}

impl LogPeer for Link {
    fn incarnation(&self, node: &str) -> Result<[u8; 16], PeerError> {
        match self.mode(node) {
            Mode::Up | Mode::Slow(_) | Mode::Jittered(_) => Ok(self.replica(node).incarnation()),
            Mode::Down => Err(PeerError::Failed("down".into())),
            Mode::Off => Err(PeerError::Off),
        }
    }

    fn append_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        self.runs.fetch_add(1, Ordering::Relaxed);
        {
            let mut runs = self.runs_to.lock().unwrap();
            let count = runs.entry(node.to_owned()).or_default();
            *count = count.saturating_add(1);
        }
        self.reach(node)?;
        let answer = self.replica(node).append_run(run);
        if let Some(wire) = self.wire() {
            wire.run(Kind::Append, run, &answer);
        }
        Ok(answer)
    }

    fn seal(
        &self,
        node: &str,
        writer: &str,
        epoch: u64,
    ) -> Result<Result<Sealed, Refusal>, PeerError> {
        self.calls[0].fetch_add(1, Ordering::Relaxed);
        if let Some(hook) = self.on_seal.lock().unwrap().as_ref() {
            hook(node);
        }
        self.reach(node)?;
        let mut answer = self.replica(node).seal(writer, epoch);
        if let (Some(edit), Ok(sealed)) = (self.edit_seal.lock().unwrap().as_ref(), &mut answer) {
            edit(node, sealed);
        }
        if let Some(wire) = self.wire() {
            wire.seal(epoch, &answer);
        }
        Ok(answer)
    }

    fn read(
        &self,
        node: &str,
        range: &ReadRange<'_>,
        incarnation: Option<[u8; 16]>,
        out: &mut Vec<u8>,
    ) -> Result<Result<ReadAnswer, Refusal>, PeerError> {
        self.calls[1].fetch_add(1, Ordering::Relaxed);
        let mut reads_to = self.reads_to.lock().unwrap();
        let count = reads_to.entry(node.to_owned()).or_default();
        *count = count.saturating_add(1);
        drop(reads_to);
        self.read_froms.lock().unwrap().push(range.from);
        self.reach(node)?;
        if self.failing_reads.lock().unwrap().contains(node) {
            return Err(PeerError::Failed("read lost".into()));
        }
        let replica = self.replica(node);
        if incarnation.is_some_and(|id| id != replica.incarnation()) {
            return Ok(Err(Refusal::WrongIncarnation));
        }
        let mut answer = replica.read(range, out);
        if let (Some(edit), Ok(read)) = (self.edit_read.lock().unwrap().as_ref(), &mut answer) {
            edit(node, read);
        }
        if let Some(wire) = self.wire() {
            wire.read(range, incarnation, &answer, replica.incarnation(), out);
        }
        Ok(answer)
    }

    fn recover_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError> {
        self.calls[2].fetch_add(1, Ordering::Relaxed);
        let hook = self.on_recover.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(node);
        }
        self.reach(node)?;
        if self.failing_recovers.lock().unwrap().contains(node) {
            return Err(PeerError::Failed("recover lost".into()));
        }
        let bytes = run.frames.iter().map(|f| f.len() as u64).sum::<u64>();
        self.recovered_bytes.fetch_add(bytes, Ordering::Relaxed);
        let answer = self.replica(node).recover_run(run);
        if let Some(wire) = self.wire() {
            wire.run(Kind::Recover, run, &answer);
        }
        Ok(answer)
    }
}

impl Link {
    /// The wire counter, when one is set.
    fn wire(&self) -> Option<Arc<Wire>> {
        self.wire.lock().unwrap().clone()
    }

    /// Waits or fails as `node`'s mode says, before a call reaches it.
    fn reach(&self, node: &str) -> Result<(), PeerError> {
        match self.mode(node) {
            Mode::Up => Ok(()),
            mode @ (Mode::Slow(_) | Mode::Jittered(_)) => {
                jitter::pause(mode);
                Ok(())
            }
            Mode::Down => Err(PeerError::Failed("down".into())),
            Mode::Off => Err(PeerError::Off),
        }
    }
}

pub(super) struct Fleet {
    pub(super) zone: Option<String>,
    pub(super) candidates: Vec<Candidate>,
}

pub(super) struct FleetRef(pub(super) Arc<Mutex<Fleet>>);

impl Peers for FleetRef {
    fn own_zone(&self) -> Option<String> {
        self.0.lock().unwrap().zone.clone()
    }

    fn candidates(&self) -> Vec<Candidate> {
        self.0.lock().unwrap().candidates.clone()
    }
}

pub(super) struct Own(pub(super) Arc<Mutex<Option<Arc<QuorumReplica>>>>);

impl OwnCopy for Own {
    fn replica(&self) -> Option<Arc<QuorumReplica>> {
        self.0.lock().unwrap().clone()
    }
}

pub(super) struct Rig {
    pub(super) _dir: TempDir,
    pub(super) link: Arc<Link>,
    pub(super) fleet: Arc<Mutex<Fleet>>,
    pub(super) own: Arc<Mutex<Option<Arc<QuorumReplica>>>>,
    pub(super) state: Arc<MemState>,
    /// The log's state operations, counted (reads through `state` are not).
    pub(super) counts: Arc<StateCounts>,
    /// The next sync of the writer's own disk sleeps this many ms.
    pub(super) stall: Arc<AtomicU64>,
    pub(super) log: QuorumLog,
}

pub(super) fn config() -> QuorumConfig {
    QuorumConfig {
        ack_timeout: Duration::from_millis(500),
        open_backoff: Duration::ZERO,
        seal_timeout: Duration::from_millis(500),
        forget_idle: Duration::ZERO,
        ..QuorumConfig::default()
    }
}

/// The writer `w` in zone a, peers `b1`, `b2` in zone b and `c1` in zone c.
pub(super) fn rig(config: QuorumConfig) -> Rig {
    let dir = TempDir::new("quorum-writer");
    let link = Arc::new(Link::default());
    let stall = Arc::new(AtomicU64::new(0));
    for node in ["w", "a2", "b1", "b2", "c1"] {
        let disk = FsDisk::new(dir.path().join(node)).unwrap();
        let disk: Box<dyn Disk> = if node == "w" {
            Box::new(Stalling {
                inner: disk,
                stall: Arc::clone(&stall),
            })
        } else {
            Box::new(disk)
        };
        let replica = Arc::new(QuorumReplica::open(disk).unwrap());
        link.replicas
            .lock()
            .unwrap()
            .insert(node.to_owned(), replica);
    }
    let own = Arc::new(Mutex::new(Some(link.replica("w"))));
    let fleet = Arc::new(Mutex::new(Fleet {
        zone: Some("a".into()),
        candidates: vec![
            Candidate {
                node_id: "a2".into(),
                zone: "a".into(),
            },
            Candidate {
                node_id: "b1".into(),
                zone: "b".into(),
            },
            Candidate {
                node_id: "b2".into(),
                zone: "b".into(),
            },
            Candidate {
                node_id: "c1".into(),
                zone: "c".into(),
            },
        ],
    }));
    let state = Arc::new(MemState::new(1 << 20));
    let counts = Arc::new(StateCounts::new("memory"));
    let log = QuorumLog::new(
        "w",
        "t/",
        Arc::new(MeteredState::new(
            Arc::clone(&state) as Arc<dyn StateStore>,
            Arc::clone(&counts),
        )),
        Box::new(FleetRef(Arc::clone(&fleet))),
        Arc::clone(&link) as Arc<dyn LogPeer>,
        Box::new(Own(Arc::clone(&own))),
        config,
    );
    Rig {
        _dir: dir,
        link,
        fleet,
        own,
        state,
        counts,
        stall,
        log,
    }
}

pub(super) fn frame(n: u64) -> Vec<u8> {
    format!("frame-{n}-{}", "x".repeat(usize::try_from(n % 7).unwrap())).into_bytes()
}

/// The peers of the open epoch, from the register.
pub(super) fn peers_of(rig: &Rig, epoch: u64) -> Vec<String> {
    let read = Ensembles::new(rig.state.as_ref(), "t/", "w")
        .unwrap()
        .read()
        .unwrap();
    read.epoch(epoch).unwrap().fragments[0]
        .replicas
        .iter()
        .map(|r| r.node_id.clone())
        .collect()
}

/// Every entry `node` holds of `epoch`, read live.
pub(super) fn held(rig: &Rig, node: &str, epoch: u64, to: u64) -> Vec<(u64, Vec<u8>)> {
    held_from(rig, node, epoch, 0, to)
}

/// Every entry `node` holds of `epoch` from `from` to `to`, read live.
pub(super) fn held_from(
    rig: &Rig,
    node: &str,
    epoch: u64,
    from: u64,
    to: u64,
) -> Vec<(u64, Vec<u8>)> {
    let replica = rig.link.replica(node);
    let mut out = Vec::new();
    let read = replica
        .read_live(
            &ReadRange {
                writer: "w",
                epoch,
                from,
                to,
                max_bytes: 1 << 20,
                headers: false,
            },
            &mut out,
        )
        .unwrap();
    read.entries
        .into_iter()
        .map(|(n, r)| (n, out[r].to_vec()))
        .collect()
}

/// Whether `node` holds entry `n` of `epoch`.
pub(super) fn holds(rig: &Rig, node: &str, epoch: u64, n: u64) -> bool {
    let mut out = Vec::new();
    rig.link
        .replica(node)
        .read_live(
            &ReadRange {
                writer: "w",
                epoch,
                from: n,
                to: n,
                max_bytes: 1 << 20,
                headers: false,
            },
            &mut out,
        )
        .is_ok_and(|read| !read.entries.is_empty())
}

pub(super) fn expected(to: u64) -> Vec<(u64, Vec<u8>)> {
    (0..=to).map(|n| (n, frame(n))).collect()
}

/// A store whose next write fails without applying and is kept, to land
/// later as a late request would.
pub(super) struct Holding {
    pub(super) inner: MemState,
    pub(super) hold: Mutex<bool>,
    pub(super) held: Mutex<Option<(String, u64, Vec<u8>)>>,
}

impl Holding {
    pub(super) fn land(&self) {
        let (key, expected, value) = self.held.lock().unwrap().take().unwrap();
        if expected == oss_blob::register::ABSENT_GENERATION {
            self.inner.create(&key, &value).unwrap();
        } else {
            self.inner.swap(&key, expected, &value).unwrap();
        }
    }

    fn written(
        &self,
        key: &str,
        expected: u64,
        value: &[u8],
    ) -> oss_blob::BlobResult<oss_blob::SwapOutcome> {
        if std::mem::take(&mut *self.hold.lock().unwrap()) {
            *self.held.lock().unwrap() = Some((key.to_owned(), expected, value.to_vec()));
            return Err(oss_blob::BlobError::Unavailable);
        }
        if expected == oss_blob::register::ABSENT_GENERATION {
            self.inner.create(key, value)
        } else {
            self.inner.swap(key, expected, value)
        }
    }
}

impl StateStore for Holding {
    fn read(
        &self,
        key: &str,
        buf: &mut [u8],
    ) -> oss_blob::BlobResult<Option<oss_blob::RegisterRead>> {
        self.inner.read(key, buf)
    }

    fn swap(
        &self,
        key: &str,
        expected: u64,
        value: &[u8],
    ) -> oss_blob::BlobResult<oss_blob::SwapOutcome> {
        self.written(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> oss_blob::BlobResult<oss_blob::SwapOutcome> {
        self.written(key, oss_blob::register::ABSENT_GENERATION, value)
    }

    fn delete(&self, key: &str, expected: u64) -> oss_blob::BlobResult<bool> {
        self.inner.delete(key, expected)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> oss_blob::BlobResult<oss_blob::ListPage> {
        // LIST: passes the test store's listing through; nothing here calls it.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}
