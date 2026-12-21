//! The quorum write log's writer side (docs/specs/ebs-quorum-writer,
//! ADR 0901): epochs opened in the node's ensemble register, frames sent
//! to the writer's own replica and two peers in two other zones, and a
//! frame acked once the own copy and one peer hold it synced.
//!
//! [`QuorumLog`] is driven by one flusher: [`QuorumLog::open_epoch`]
//! before an epoch's first frame, then [`QuorumLog::append`] for each
//! frame in ordinal order. An append whose quorum is not known within the
//! ack timeout stays pending: its bytes are read back from the own journal
//! and resent ahead of later frames, never sent with other bytes. A fence
//! or a refusal of the own copy ends the epoch; the next open closes it
//! (sealed, recovered, closed at its last entry in the register) before
//! opening the next, as it closes a previous process's open epoch after a
//! restart in place (docs/specs/ebs-quorum-takeover T4).

mod close;
mod degraded;
mod forget;
mod idle_roll;
mod open;
mod own;
mod pick;
mod plan;
mod reopen;
mod retire;
mod roll;
mod send;
mod stats;
mod workers;

pub use close::{
    CloseConfig, CloseError, Closed, Force, close_epoch, close_own_epoch, force_close_epoch,
};
pub use forget::FORGET_IDLE;
pub use pick::{Candidate, rank};
pub use stats::QuorumStats;

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use oss_blob::StateStore;
use oss_cluster::log_ensemble::EnsembleRead;
use oss_quorum_log::{QuorumReplica, ReadAnswer, ReadRange, Refusal, Run, RunAnswer, Sealed};

use stats::Counters;
use workers::Workers;

/// How the quorum log waits and gives up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuorumConfig {
    /// How long an append waits for its quorum.
    pub ack_timeout: Duration,
    /// Unknown appends in a row after which the epoch ends.
    pub max_unknown: u32,
    /// The most entries a peer may be behind and still be sent new ones;
    /// further behind it gets catch-up runs only.
    pub lag_entries: u64,
    /// The wait after a refused open, doubling up to a minute; after an
    /// open refused for too few zones, up to [`Self::peer_refused_for`].
    pub open_backoff: Duration,
    /// How long a peer that refused an incarnation call is passed over.
    /// Short: a peer still starting (its replica not open yet, or its old
    /// process's lease still listed) answers seconds later.
    pub peer_refused_for: Duration,
    /// How long a committer window stays open after its first record;
    /// zero sends it as soon as no append is in flight.
    pub window: Duration,
    /// How long the seal calls of closing an earlier epoch may take.
    pub seal_timeout: Duration,
    /// How long after an open's register write complete epochs get a
    /// register write of their own ([`FORGET_IDLE`]).
    pub forget_idle: Duration,
    /// How long a peer may stay behind the landed entries before the
    /// epoch is rolled to a new set without it; zero never rolls.
    pub roll_after: Duration,
    /// The bytes the epoch being written may hold for its trim point (a
    /// shard whose records stay unpublished) before it is rolled, so the
    /// held bytes stop growing; zero never rolls for it.
    pub roll_held_bytes: u64,
    /// With fewer than two other zones answering, open (or roll to) an
    /// epoch whose two peers are both in the one other zone that answers
    /// (docs/specs/ebs-zone-loss-writes Z1), instead of refusing.
    pub degraded_zones: bool,
}

/// The default of [`QuorumConfig::peer_refused_for`].
pub const PEER_REFUSED_FOR: Duration = Duration::from_secs(5);

impl Default for QuorumConfig {
    fn default() -> Self {
        Self {
            ack_timeout: Duration::from_millis(2000),
            max_unknown: 8,
            lag_entries: 4096,
            open_backoff: Duration::from_secs(1),
            peer_refused_for: PEER_REFUSED_FOR,
            window: Duration::ZERO,
            seal_timeout: Duration::from_millis(5000),
            forget_idle: FORGET_IDLE,
            roll_after: Duration::ZERO,
            roll_held_bytes: 0,
            degraded_zones: false,
        }
    }
}

/// Why a peer did not answer a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PeerError {
    /// The peer runs no replica.
    Off,
    /// Its replica is still opening.
    Starting,
    /// The call failed, with why.
    Failed(String),
}

impl fmt::Display for PeerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => f.write_str("the peer runs no quorum log replica"),
            Self::Starting => f.write_str("the peer's quorum log replica is starting"),
            Self::Failed(why) => write!(f, "quorum log peer call failed: {why}"),
        }
    }
}

/// Calls to a peer's replica, over the transport in a node.
pub trait LogPeer: Send + Sync {
    /// The peer's journal incarnation id.
    ///
    /// # Errors
    ///
    /// When the peer did not answer with one.
    fn incarnation(&self, node: &str) -> Result<[u8; 16], PeerError>;

    /// Sends a run of frames to the peer's replica.
    ///
    /// The call must return within a bound (the transport's timeout): a
    /// worker thread waits on it, and the peer gets no other run until it
    /// returns.
    ///
    /// # Errors
    ///
    /// When the call got no answer from the replica.
    fn append_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError>;

    /// Seals `epoch` of `writer` at the peer's replica: its answer, or its
    /// refusal. The request carries no incarnation; the caller compares
    /// the answer's with the fragment's.
    ///
    /// # Errors
    ///
    /// When the call got no answer from the replica.
    fn seal(
        &self,
        node: &str,
        writer: &str,
        epoch: u64,
    ) -> Result<Result<Sealed, Refusal>, PeerError>;

    /// Reads entries of a sealed epoch from the peer's replica into `out`,
    /// refused unless its incarnation is `incarnation` when one is given:
    /// each entry's ordinal and range in `out`, or the refusal. `out` is
    /// cleared first, as the replica's own read does; once the call
    /// returns, the caller accounts for the bytes it holds.
    ///
    /// # Errors
    ///
    /// When the call got no answer from the replica, or an answer no
    /// replica gives for `range`.
    fn read(
        &self,
        node: &str,
        range: &ReadRange<'_>,
        incarnation: Option<[u8; 16]>,
        out: &mut Vec<u8>,
    ) -> Result<Result<ReadAnswer, Refusal>, PeerError>;

    /// Writes a run of recovered entries into a sealed epoch at the peer's
    /// replica, accepted only where it holds nothing or identical bytes.
    ///
    /// # Errors
    ///
    /// When the call got no answer from the replica.
    fn recover_run(&self, node: &str, run: &Run<'_>) -> Result<RunAnswer, PeerError>;
}

/// The live nodes that may hold the log, from the leases.
pub trait Peers: Send + Sync {
    /// This node's zone, if it has one.
    fn own_zone(&self) -> Option<String>;
    /// Live nodes advertising an open replica, with their zones.
    fn candidates(&self) -> Vec<Candidate>;
    /// For each of `nodes`, whether [`Self::candidates`] lists it, asked
    /// on every landed append: an implementation answers without
    /// building the list where it can.
    fn listed(&self, nodes: [&str; 2]) -> [bool; 2] {
        let candidates = self.candidates();
        nodes.map(|node| candidates.iter().any(|c| c.node_id == node))
    }
    /// The zone of `node` while its lease is live, whether or not it is a
    /// candidate: a draining node is no candidate, yet still answers the
    /// epochs it holds, so it may stay the remaining peer of a roll.
    fn zone_of(&self, node: &str) -> Option<String> {
        // ALLOC: the live candidates, a roll check at most once a roll_after.
        self.candidates()
            .into_iter()
            .find(|c| c.node_id == node)
            .map(|c| c.zone)
    }
}

/// The node's own replica, once it opened.
pub trait OwnCopy: Send + Sync {
    /// The replica, or `None` while it is not open.
    fn replica(&self) -> Option<Arc<QuorumReplica>>;
}

/// Why an epoch did not open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenRefusal {
    /// The own replica is not open yet.
    NotReady,
    /// An earlier refusal's backoff has not passed.
    Backoff,
    /// The log ended (the register is full, or another process of this
    /// node id opened an epoch above this process's): it opens no other.
    Terminal(String),
    /// An earlier epoch is open and closing it failed.
    NotClosed {
        /// The epoch.
        epoch: u64,
        /// Why the close failed.
        why: String,
    },
    /// This node has no zone.
    NoZone,
    /// Fewer than two other zones have a replica that answered.
    TooFewZones,
    /// The register could not be read or written, with why.
    Register(String),
    /// A worker thread could not be started.
    NoThreads,
}

impl fmt::Display for OpenRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotReady => f.write_str("the node's quorum log replica is not open"),
            Self::Backoff => f.write_str("waiting before opening a quorum log epoch again"),
            Self::Terminal(why) => write!(f, "quorum log ended: {why}"),
            Self::NotClosed { epoch, why } => {
                write!(f, "earlier quorum epoch {epoch} not closed: {why}")
            }
            Self::NoZone => f.write_str("this node has no zone for the quorum log"),
            Self::TooFewZones => f.write_str("fewer than 3 zones hold quorum log replicas"),
            Self::Register(why) => write!(f, "quorum log ensemble register: {why}"),
            Self::NoThreads => f.write_str("could not start the quorum log threads"),
        }
    }
}

impl std::error::Error for OpenRefusal {}

/// How an append ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Appended {
    /// The own copy and a peer hold the frame synced.
    Landed,
    /// The frame is past the replica's bound: nothing was sent and the
    /// ordinal is not used.
    TooLarge,
    /// The frame may be held. With `end` the epoch is over and the next
    /// open closes it; without, it stays pending at its ordinal.
    Unknown {
        /// Whether the epoch ended.
        end: bool,
        /// Why.
        reason: String,
    },
    /// The own copy and a peer hold the frame synced, and the epoch was
    /// then rolled past a failing peer: the next frame goes to a new epoch
    /// (opened by the next [`QuorumLog::open_epoch`]).
    Rolled,
    /// Nothing was sent: the own copy was still writing an earlier entry
    /// at the deadline. The ordinal is not used and the epoch stays open.
    NotSent {
        /// Why.
        reason: String,
    },
}

/// The epoch being written.
struct Epoch {
    epoch: u64,
    /// The own copy the epoch was opened on; weak, so a closed replica's
    /// journal is let go (an in-process restart reopens it) and the epoch
    /// ends at its next append.
    own: Weak<QuorumReplica>,
    /// The fragment's replicas, the own copy first, with incarnations.
    replicas: [(String, [u8; 16]); workers::SLOTS],
    /// The next ordinal expected.
    next: u64,
    /// Unknown appends in a row.
    unknown: u32,
    /// When the epoch opened.
    opened_at: Instant,
    /// For each peer slot, since when it has been behind the landed
    /// entries, and the ordinal it must reach to count as caught up.
    behind: [Option<(Instant, u64)>; workers::SLOTS],
    /// For each peer slot, since when its node has been missing from the
    /// live candidates, as the upkeep last looked.
    missing: [Option<Instant>; workers::SLOTS],
}

/// What the flusher changes, under one lock.
#[derive(Default)]
struct Live {
    register: Option<EnsembleRead>,
    /// Nonces of opens whose outcome stayed unknown: such an epoch, seen
    /// later, never had a frame and is closed empty.
    unseen: Vec<[u8; 16]>,
    epoch: Option<Epoch>,
    /// Nonces of the epochs this process wrote in the register (opened, or
    /// an unseen attempt it found and closed), kept only while the register
    /// holds them: at most its epoch bound.
    mine: Vec<[u8; 16]>,
    /// The first epoch this process opened.
    first_opened: Option<u64>,
    /// Epochs this process ended, closed by the next open.
    ended: Vec<u64>,
    /// Epochs this process ended that are closed, with their last entries,
    /// until the committer takes them.
    closed: Vec<(u64, Option<u64>)>,
    /// Epochs this process opened that hold nothing unpublished, until a
    /// register write drops them (at most the register's epoch bound).
    complete: Vec<u64>,
    /// When an open last wrote the register, or a standalone forget last
    /// tried to.
    written_at: Option<Instant>,
    terminal: Option<String>,
    /// The node is leaving: no epoch opens again (docs/specs/ebs-quorum-retire).
    retiring: bool,
    /// The epochs a previous process left open are closed, or an open ran.
    previous_closed: bool,
    next_open: Option<Instant>,
    backoff: Duration,
    /// Peers that refused an incarnation call, and when.
    refused: Vec<(String, Instant)>,
    /// Peers this process rolled away from, and when (dropped after the
    /// cooldown).
    rolled_from: Vec<(String, Instant)>,
    /// When a roll was last considered past its first checks.
    roll_checked: Option<Instant>,
    /// The replicas a roll chose, and when, for the next open.
    prepared: Option<(Instant, ReplicaSet)>,
    /// The epoch whose held bytes passed the bound: rolled after its next
    /// landed append.
    roll_held: Option<u64>,
    /// The degraded epoch asked to go back to three zones, so its roll is
    /// counted as a return, not a held-bytes roll.
    return_asked: Option<u64>,
    /// The epoch asked to roll so a shard of this process can reopen from
    /// its own log, so its roll is counted as one.
    reopen_asked: Option<u64>,
    /// Before when a close for a reopen is not tried again after one
    /// failed: the retries of a client's writes make no register request.
    reopen_close_after: Option<Instant>,
    /// Since when two other zones have had live candidates while the epoch
    /// being written is degraded.
    zones_back_since: Option<Instant>,
}

/// An epoch's replicas: node id and incarnation, own copy first.
type ReplicaSet = [(String, [u8; 16]); workers::SLOTS];

/// The writer side of one node's quorum log.
pub struct QuorumLog {
    node: String,
    base: String,
    state: Arc<dyn StateStore>,
    peers: Box<dyn Peers>,
    link: Arc<dyn LogPeer>,
    own: Box<dyn OwnCopy>,
    config: Mutex<QuorumConfig>,
    live: Mutex<Live>,
    workers: Workers,
    counters: Counters,
}

impl fmt::Debug for QuorumLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QuorumLog")
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

impl QuorumLog {
    /// The log of `node`, its register under `base` in `state`.
    pub fn new(
        node: &str,
        base: &str,
        state: Arc<dyn StateStore>,
        peers: Box<dyn Peers>,
        link: Arc<dyn LogPeer>,
        own: Box<dyn OwnCopy>,
        config: QuorumConfig,
    ) -> Self {
        Self {
            // ALLOC: the node id or base, once a log.
            node: node.to_owned(),
            // ALLOC: the node id or base, once a log.
            base: base.to_owned(),
            state,
            peers,
            workers: Workers::start(Arc::clone(&link)),
            link,
            own,
            config: Mutex::new(config),
            live: Mutex::new(Live::default()),
            counters: Counters::default(),
        }
    }

    /// Changes how the log waits; the next append reads it.
    pub fn set_config(&self, config: QuorumConfig) {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = config;
    }

    pub(crate) fn config(&self) -> QuorumConfig {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How long a committer window stays open after its first record now.
    pub(crate) fn window(&self) -> Duration {
        self.config().window
    }

    fn live(&self) -> MutexGuard<'_, Live> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the log has done.
    pub fn stats(&self) -> QuorumStats {
        let mut stats = self.counters.snapshot();
        let lost = self
            .workers
            .shared
            .lost
            .load(std::sync::atomic::Ordering::Relaxed);
        stats.peers_lost = lost;
        let resent = self
            .workers
            .shared
            .resent
            .load(std::sync::atomic::Ordering::Relaxed);
        stats.resent = resent;
        let out = self.workers.shared.lock().iter().filter(|s| s.busy).count();
        stats.runs_out = u64::try_from(out).unwrap_or(u64::MAX);
        stats
    }
}
