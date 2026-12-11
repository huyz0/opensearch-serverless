//! Copies from a peer first (docs/specs/ebs-peer-reads): the copier asks
//! the nodes likely to hold a shard's extents before S3, and remembers for
//! a while which peer missed which shard, and which peer failed or was
//! slow, so a wrong guess costs one call a peer, not one an extent.

mod on_disks;
mod on_disks_read;
mod read_through;
mod watched;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::copy::{Blob, CopyReport, Extents, Pace};
use oss_blob::{BlobError, BlobResult, BlobStore, FsStore, RelayCopier, ShardCopier};

pub use on_disks::OpenedOnDisks;
pub use on_disks_read::{ON_DISKS_BUDGET, OnDisksReadStats, SHARD_COOL_FOR};
pub(super) use read_through::PeerFirst;
pub use read_through::{LARGE_READ, MAX_READ_THROUGH, READ_DEADLINE, ReadStats};
use watched::{Blame, Watched};
pub use watched::{FIRST_BYTE, MIN_PEER_RATE};

/// The most peers asked for one extent.
pub const MAX_ASKED: usize = 2;

/// Misses remembered, at most: by (peer, shard) and by peer together.
pub const MISSES_MAX: usize = 10_000;

/// How long a peer that did not hold a shard's extent is not asked for
/// that shard again.
const NOT_FOUND_FOR: Duration = Duration::from_secs(60);

/// How long a busy peer is not asked again, for any shard.
const BUSY_FOR: Duration = Duration::from_secs(2);

/// How long a peer that was slower than its allowance is not asked again.
const SLOW_FOR: Duration = Duration::from_secs(60);

/// How long a peer that timed out, could not be reached, or does not know
/// the action is not asked again, for any shard.
const FAILED_FOR: Duration = Duration::from_secs(300);

/// One peer to ask: its node id and a read-only store over it.
pub struct Peer {
    /// The node.
    pub id: String,
    /// Its local copies, as a store.
    pub store: Arc<dyn BlobStore>,
}

/// Why no peer is asked for a shard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoPeer {
    /// Peer reads are off.
    Off,
    /// This node's lease names no zone.
    NoZone,
    /// Every candidate is in another zone, or names none.
    OtherZone,
    /// No candidate: the index is not known here, or no node ranks.
    Unknown,
}

/// Who to ask for a shard's extents before S3.
pub trait PeerSource: Send + Sync {
    /// The peers to ask for shard `shard` (`index/n`), best first, never
    /// empty; or why there are none. Asked once a batch; no request.
    ///
    /// # Errors
    ///
    /// Why no peer is asked.
    fn peers(&self, shard: &str) -> Result<Vec<Peer>, NoPeer>;

    /// The nodes a search's read missing the local copies of shard
    /// `shard` (`index/n`) may ask before S3, best first, never empty, and
    /// whether it asks them at all; or why there are none. Asked once a
    /// miss; no request. None by default.
    ///
    /// # Errors
    ///
    /// Why no peer is a candidate.
    fn read_peers(&self, _shard: &str) -> Result<ReadPeers, NoPeer> {
        Err(NoPeer::Off)
    }

    /// A store over node `id`'s local copies whose reads wait at most
    /// [`READ_DEADLINE`]; `None` by default.
    fn read_store(&self, _id: &str) -> Option<Arc<dyn BlobStore>> {
        None
    }

    /// A store over node `id`'s local copies for a read of a shard on
    /// node disks: calls of at most 1 MiB, each waiting as long as its
    /// length allows, a part held answered with the bytes held. `None` by
    /// default.
    fn on_disks_store(&self, _id: &str) -> Option<Arc<dyn BlobStore>> {
        None
    }
}

/// The candidates of a search's read that misses the local copies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadPeers {
    /// Whether the read asks one (`read_through`), or only counts that it
    /// would have.
    pub on: bool,
    /// The candidates' node ids, best first, never empty.
    pub ids: Vec<String>,
}

/// What peer copies have done since the node started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PeerStats {
    /// Extents a peer was asked for.
    pub asked: u64,
    /// Extents copied from a peer (each one S3 GET or more avoided).
    pub extents: u64,
    /// Bytes copied from peers.
    pub bytes: u64,
    /// Peers that did not hold the extent.
    pub not_found: u64,
    /// Peers that were busy.
    pub busy: u64,
    /// Peers slower than their allowance.
    pub slow: u64,
    /// Peers that failed otherwise (timeout, unreachable, unknown action).
    pub failed: u64,
    /// Peers whose bytes failed a file's own checksum: blamed and left
    /// alone as a failing peer, the extent then copied from S3.
    pub corrupt: u64,
    /// Batches with no peer because this node names no zone.
    pub no_zone: u64,
    /// Batches whose candidates were all in other zones.
    pub other_zone: u64,
    /// Batches with no candidate at all.
    pub no_candidate: u64,
}

impl PeerStats {
    /// The stats as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one short object a stats call.
        format!(
            "{{\"asked\":{},\"extents\":{},\"bytes\":{},\"not_found\":{},\"busy\":{},\"slow\":{},\"failed\":{},\"corrupt\":{},\"no_zone\":{},\"other_zone\":{},\"no_candidate\":{}}}",
            self.asked,
            self.extents,
            self.bytes,
            self.not_found,
            self.busy,
            self.slow,
            self.failed,
            self.corrupt,
            self.no_zone,
            self.other_zone,
            self.no_candidate
        )
    }
}

/// How a peer failed a read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Miss {
    /// It did not hold the extent.
    NotFound,
    /// It was busy.
    Busy,
    /// It failed otherwise.
    Failed,
}

/// Peers not asked until a time: for one shard, or for every shard.
#[derive(Default)]
struct Misses {
    /// By peer, then shard: did not hold it.
    shards: HashMap<String, HashMap<String, Instant>>,
    /// By peer: busy, slow or failing.
    peers: HashMap<String, Instant>,
    /// Entries in both.
    count: usize,
}

impl Misses {
    fn missed(&self, peer: &str, shard: &str, now: Instant) -> bool {
        let until = |at: Option<&Instant>| at.is_some_and(|at| now < *at);
        until(self.peers.get(peer))
            || until(self.shards.get(peer).and_then(|shards| shards.get(shard)))
    }

    /// Drops the entries past their time.
    fn sweep(&mut self, now: Instant) {
        self.peers.retain(|_, at| now < *at);
        self.shards.retain(|_, shards| {
            shards.retain(|_, at| now < *at);
            !shards.is_empty()
        });
        self.count = self
            .shards
            .values()
            .map(HashMap::len)
            .fold(self.peers.len(), usize::saturating_add);
    }

    /// Remembers a miss until `until`; false when full of live entries.
    fn note(&mut self, (peer, shard): (&str, Option<&str>), until: Instant, now: Instant) -> bool {
        if self.count >= MISSES_MAX {
            self.sweep(now);
        }
        if self.count >= MISSES_MAX {
            return false;
        }
        // ALLOC: one entry a miss, at most MISSES_MAX.
        let fresh = match shard {
            None => self.peers.insert(peer.to_owned(), until).is_none(),
            Some(shard) => self
                .shards
                .entry(peer.to_owned())
                .or_default()
                .insert(shard.to_owned(), until)
                .is_none(),
        };
        self.count = self.count.saturating_add(usize::from(fresh));
        true
    }
}

/// The peer side of the copies: the source, the pace and index copies
/// share, misses, counters.
#[derive(Default)]
pub(super) struct PeerReads {
    source: OnceLock<Arc<dyn PeerSource>>,
    parts: OnceLock<(Arc<dyn Pace>, Arc<Extents>)>,
    /// Set once a batch found peer reads on: the stats are shown from then.
    on: AtomicBool,
    misses: Mutex<Misses>,
    asked: AtomicU64,
    extents: AtomicU64,
    bytes: AtomicU64,
    not_found: AtomicU64,
    busy: AtomicU64,
    slow: AtomicU64,
    failed: AtomicU64,
    corrupt: AtomicU64,
    no_zone: AtomicU64,
    other_zone: AtomicU64,
    no_candidate: AtomicU64,
    /// What searches' reads that missed the local copies did.
    reads: read_through::ReadCounters,
    /// The misses searches' reads saw: kept apart, so a foreground miss
    /// (a range crossing extents, a 25 ms deadline) never keeps the copier
    /// from a peer, which would cost S3 GETs.
    read_misses: Mutex<Misses>,
    /// The shards on node disks this node opened.
    on_disks: on_disks::OnDisks,
    /// What reads of those shards did.
    on_disks_reads: on_disks_read::OnDisksReads,
}

fn lock(misses: &Mutex<Misses>) -> std::sync::MutexGuard<'_, Misses> {
    misses.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Remembers in `misses` that `peer` failed `shard` with `error`: a peer
/// without the extent for that shard, a busy or failing one for every
/// shard. Says which kind it was.
fn remember(misses: &Mutex<Misses>, peer: &str, shard: &str, error: &BlobError) -> Miss {
    let (miss, scope, wait) = match error {
        BlobError::NotFound => (Miss::NotFound, Some(shard), NOT_FOUND_FOR),
        BlobError::Throttled | BlobError::Busy => (Miss::Busy, None, BUSY_FOR),
        _ => (Miss::Failed, None, FAILED_FOR),
    };
    note(misses, peer, scope, wait);
    miss
}

/// Remembers in `misses` that `peer` is not asked for `shard` (every shard
/// when `None`) for `wait`.
fn note(misses: &Mutex<Misses>, peer: &str, shard: Option<&str>, wait: Duration) {
    let now = Instant::now();
    let Some(until) = now.checked_add(wait) else {
        return;
    };
    lock(misses).note((peer, shard), until, now);
}

/// The copiers over one batch's peers, built once a batch.
pub(super) struct BatchPeers {
    peers: Vec<(String, Arc<Watched>, RelayCopier)>,
}

impl BatchPeers {
    /// Whether any peer is asked in this batch.
    pub(super) fn any(&self) -> bool {
        !self.peers.is_empty()
    }
}

impl PeerReads {
    /// Sets the pace and extent index peer copies share with the copier.
    pub(super) fn set_parts(&self, pace: Arc<dyn Pace>, extents: Arc<Extents>) {
        self.parts.set((pace, extents)).ok();
    }

    /// The copiers over the peers to ask for `shard`'s batch.
    pub(super) fn batch(&self, shard: &str) -> BatchPeers {
        let (Some(source), Some((pace, extents))) = (self.source.get(), self.parts.get()) else {
            // ALLOC: none.
            return BatchPeers { peers: Vec::new() };
        };
        let found = source.peers(shard);
        if !matches!(found, Err(NoPeer::Off)) {
            self.on.store(true, Ordering::Relaxed);
        }
        let counter = match &found {
            Ok(_) | Err(NoPeer::Off) => None,
            Err(NoPeer::NoZone) => Some(&self.no_zone),
            Err(NoPeer::OtherZone) => Some(&self.other_zone),
            Err(NoPeer::Unknown) => Some(&self.no_candidate),
        };
        if let Some(counter) = counter {
            counter.fetch_add(1, Ordering::Relaxed);
        }
        let peers = found
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                let watched = Arc::new(Watched::new(p.store));
                let copier =
                    RelayCopier::new(Arc::clone(&watched) as Arc<dyn BlobStore>, Arc::clone(pace))
                        .with_extents(Arc::clone(extents));
                (p.id, watched, copier)
            })
            .collect();
        BatchPeers { peers }
    }

    /// Copies `blob` of `shard` from at most [`MAX_ASKED`] peers not
    /// missed lately; `None` when no peer copied it (S3 next). An error
    /// not of the peer's making (no room, the local disk) ends the asks:
    /// S3 would meet it too.
    pub(super) fn copy(
        &self,
        batch: &BatchPeers,
        shard: &str,
        blob: Blob<'_>,
        (into, buf): (&FsStore, &mut [u8]),
    ) -> Option<BlobResult<CopyReport>> {
        let mut asked = 0usize;
        for (id, watched, copier) in &batch.peers {
            if asked >= MAX_ASKED {
                break;
            }
            if self.missed(id, shard, Instant::now()) {
                continue;
            }
            watched.arm(blob.len);
            let copied = copier.copy(&[blob], into, buf);
            let blame = watched.blame();
            if blame != Blame::Untouched {
                asked = asked.saturating_add(1);
                self.asked.fetch_add(1, Ordering::Relaxed);
            }
            match (copied, blame) {
                (Ok(report), blame) => {
                    if report.copied > 0 {
                        self.extents.fetch_add(1, Ordering::Relaxed);
                        self.bytes.fetch_add(report.bytes, Ordering::Relaxed);
                    }
                    if blame == Blame::Slow {
                        self.slow.fetch_add(1, Ordering::Relaxed);
                        self.note(id, None, SLOW_FOR);
                    }
                    return Some(Ok(report));
                }
                // Bytes that failed their checksum are the peer's, whatever
                // the watch saw: the check fails a chunk it accepted, or the
                // run once the GET answered. Refused before any read (a
                // file too short to have a footer), S3 would refuse it too.
                (Err(BlobError::Corrupt(_)), blame) if blame != Blame::Untouched => {
                    self.corrupt.fetch_add(1, Ordering::Relaxed);
                    self.note(id, None, FAILED_FOR);
                }
                (Err(e), Blame::Untouched | Blame::Local | Blame::Answered) => {
                    return Some(Err(e));
                }
                (Err(_), Blame::Slow) => {
                    self.slow.fetch_add(1, Ordering::Relaxed);
                    self.note(id, None, SLOW_FOR);
                }
                (Err(e), Blame::Peer) => self.miss(id, shard, &e),
            }
        }
        None
    }

    /// Whether `peer` missed `shard`, or failed, lately, as the copier
    /// saw it.
    pub(super) fn missed(&self, peer: &str, shard: &str, now: Instant) -> bool {
        lock(&self.misses).missed(peer, shard, now)
    }

    /// Remembers that `peer` failed `shard` with `error`: a peer without
    /// the extent for that shard, a busy or failing one for every shard.
    fn miss(&self, peer: &str, shard: &str, error: &BlobError) {
        let counter = match remember(&self.misses, peer, shard, error) {
            Miss::NotFound => &self.not_found,
            Miss::Busy => &self.busy,
            Miss::Failed => &self.failed,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    fn note(&self, peer: &str, shard: Option<&str>, wait: Duration) {
        note(&self.misses, peer, shard, wait);
    }

    fn stats(&self) -> Option<PeerStats> {
        if !self.on.load(Ordering::Relaxed) {
            return None;
        }
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        Some(PeerStats {
            asked: get(&self.asked),
            extents: get(&self.extents),
            bytes: get(&self.bytes),
            not_found: get(&self.not_found),
            busy: get(&self.busy),
            slow: get(&self.slow),
            failed: get(&self.failed),
            corrupt: get(&self.corrupt),
            no_zone: get(&self.no_zone),
            other_zone: get(&self.other_zone),
            no_candidate: get(&self.no_candidate),
        })
    }
}

impl super::LocalCopies {
    /// The reader's store: `remote` with ranges inside held extents read
    /// from disk, and other ranges of a shard asked of a peer first while
    /// read-through is on (docs/specs/ebs-holder-routing).
    #[must_use]
    pub fn reader_store(&self, remote: Arc<dyn BlobStore>) -> Arc<dyn BlobStore> {
        let remote = Arc::new(PeerFirst::new(remote, Arc::clone(&self.shared)));
        Arc::new(oss_blob::copy::LocalFirst::new(
            Arc::clone(&self.local),
            remote,
            Arc::clone(&self.extents),
        ))
    }

    /// Asks `source`'s peers before S3 for each copy; once only. Returns
    /// whether this call set it.
    pub fn set_peer_source(&self, source: Arc<dyn PeerSource>) -> bool {
        self.shared.peers.source.set(source).is_ok()
    }

    /// The handler answering other nodes' reads of these copies, each
    /// answer reserved from `budget`'s transport pool.
    #[must_use]
    pub fn serving(&self, budget: oss_mem::MemoryBudget) -> crate::peer_blob::BlobReadHandler {
        crate::peer_blob::BlobReadHandler::new(
            Arc::clone(&self.local),
            Arc::clone(&self.extents),
            budget,
        )
    }

    /// What peer copies have done; `None` until a batch found peer reads
    /// on.
    #[must_use]
    pub fn peer_stats(&self) -> Option<PeerStats> {
        self.shared.peers.stats()
    }

    /// What searches' reads missing these copies did with peers; `None`
    /// until one was asked or counted.
    #[must_use]
    pub fn read_through_stats(&self) -> Option<ReadStats> {
        self.shared.peers.reads.stats()
    }
}

#[cfg(test)]
#[path = "peers/tests.rs"]
mod tests;
