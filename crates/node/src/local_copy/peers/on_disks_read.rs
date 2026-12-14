//! Reads of a shard on node disks (docs/specs/ebs-accept EA-iv): its bytes
//! have no object-store copy, so a ranged read missing the local copies
//! asks holders only, never the store below. The candidates come from the
//! peer source in their order (this zone's holders, the writers, other
//! zones), those cooling down after a miss last, never skipped. Each call
//! asks at most [`MAX_READ_THROUGH`] bytes and waits as long as its length
//! allows; one holder answers until it fails, and where its extent ends it
//! is asked again from that byte (it may hold the next extent too), then
//! the next holder carries on from the same byte (blobs are immutable). When none
//! answers, the read fails with [`BlobError::NoHolder`], retryable; if
//! every candidate failed on the transport, the shard is not asked again
//! for [`SHARD_COOL_FOR`], so a query's concurrent page reads do not each
//! dial every holder. A read must lie within its blob (the engine and the
//! prefetch clamp reads to the file's length): bytes past the end read as
//! held by no holder. A failure of the caller's sink is the caller's: it
//! comes back as it is, no holder blamed and no other asked.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};

use super::read_through::{Named, named};
use super::{BUSY_FOR, FAILED_FOR, MAX_READ_THROUGH, NOT_FOUND_FOR, PeerReads, SLOW_FOR, note};
use crate::peer_blob::call_allowance;

/// How long one read of a shard on node disks may take over all its calls
/// before it fails: a constant until measured, ahead of the search's own
/// timeout reaching the read store. It is checked before each call, so a
/// call started just before it may run its own allowance past it.
pub const ON_DISKS_BUDGET: Duration = Duration::from_secs(5);

/// How long a shard whose every candidate failed on the transport is not
/// asked again: its reads fail at once meanwhile.
pub const SHARD_COOL_FOR: Duration = Duration::from_secs(1);

/// The most shards cooling at once; past it the oldest entries are swept.
const COOLING_MAX: usize = 4_096;

/// What reads of shards on node disks did since the node started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OnDisksReadStats {
    /// Reads asked of holders.
    pub reads: u64,
    /// Peer calls made.
    pub calls: u64,
    /// Bytes holders answered.
    pub bytes: u64,
    /// Calls that carried on from where an earlier holder's extent ended.
    pub carried: u64,
    /// Calls a holder did not answer: not held, busy, slow or failed.
    pub missed: u64,
    /// Reads no holder answered: each a retryable failure.
    pub unanswered: u64,
    /// Reads failed at once while their shard cooled down.
    pub cooling: u64,
    /// Whole reads refused: a shard's blob is read by ranges.
    pub whole: u64,
    /// Extent copies no peer served: each failed and backed off, never
    /// copied from the object store.
    pub unserved_copies: u64,
    /// Searches whose shard was open on a commit older than the newest and
    /// no holder answered it: each a 503 on an older commit, counted apart
    /// from `unanswered`, which also counts reads of the newest one.
    pub older_unanswered: u64,
    /// Of those, searches asked again that the newest commit answered.
    pub retry_answered: u64,
}

/// What a search of a shard on node disks, open on an older commit than the
/// newest, did when no holder answered it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OlderCommit {
    /// No holder answered the older commit.
    Unanswered,
    /// The newest commit answered the search.
    Answered,
}

impl OnDisksReadStats {
    /// The stats as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one short object a stats call.
        format!(
            "{{\"reads\":{},\"calls\":{},\"bytes\":{},\"carried\":{},\"missed\":{},\"unanswered\":{},\"cooling\":{},\"whole\":{},\"unserved_copies\":{},\"older_unanswered\":{},\"retry_answered\":{}}}",
            self.reads,
            self.calls,
            self.bytes,
            self.carried,
            self.missed,
            self.unanswered,
            self.cooling,
            self.whole,
            self.unserved_copies,
            self.older_unanswered,
            self.retry_answered
        )
    }
}

/// The counters behind [`OnDisksReadStats`], and the shards cooling down.
#[derive(Default)]
pub(in crate::local_copy) struct OnDisksReads {
    reads: AtomicU64,
    calls: AtomicU64,
    bytes: AtomicU64,
    carried: AtomicU64,
    missed: AtomicU64,
    unanswered: AtomicU64,
    cooling: AtomicU64,
    whole: AtomicU64,
    unserved_copies: AtomicU64,
    older_unanswered: AtomicU64,
    retry_answered: AtomicU64,
    /// Shards not asked until the instant.
    cool: Mutex<HashMap<String, Instant>>,
    /// Shards whose search was last retried on the newest commit, at.
    retried_at: Mutex<HashMap<String, Instant>>,
}

fn add(counter: &AtomicU64, n: u64) {
    counter.fetch_add(n, Ordering::Relaxed);
}

impl OnDisksReads {
    /// The stats; `None` while no read was asked.
    pub(in crate::local_copy) fn stats(&self) -> Option<OnDisksReadStats> {
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let stats = OnDisksReadStats {
            reads: get(&self.reads),
            calls: get(&self.calls),
            bytes: get(&self.bytes),
            carried: get(&self.carried),
            missed: get(&self.missed),
            unanswered: get(&self.unanswered),
            cooling: get(&self.cooling),
            whole: get(&self.whole),
            unserved_copies: get(&self.unserved_copies),
            older_unanswered: get(&self.older_unanswered),
            retry_answered: get(&self.retry_answered),
        };
        (stats != OnDisksReadStats::default()).then_some(stats)
    }

    pub(in crate::local_copy) fn note_older(&self, what: OlderCommit) {
        add(
            match what {
                OlderCommit::Unanswered => &self.older_unanswered,
                OlderCommit::Answered => &self.retry_answered,
            },
            1,
        );
    }

    /// Whether a search of `shard` may look for a newer commit now: once a
    /// [`SHARD_COOL_FOR`] a shard, so failed searches do not each read the
    /// register.
    fn retry_due(&self, shard: &str, now: Instant) -> bool {
        let mut at = self
            .retried_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if at
            .get(shard)
            .is_some_and(|last| now.saturating_duration_since(*last) < SHARD_COOL_FOR)
        {
            return false;
        }
        if at.len() >= COOLING_MAX {
            at.retain(|_, last| now.saturating_duration_since(*last) < SHARD_COOL_FOR);
        }
        if at.len() >= COOLING_MAX {
            return false;
        }
        // ALLOC: one entry a shard retried lately, at most COOLING_MAX.
        at.insert(shard.to_owned(), now);
        true
    }

    fn cooling(&self, shard: &str, now: Instant) -> bool {
        let cool = self.cool.lock().unwrap_or_else(PoisonError::into_inner);
        cool.get(shard).is_some_and(|until| now < *until)
    }

    fn cool_down(&self, shard: &str, now: Instant) {
        let Some(until) = now.checked_add(SHARD_COOL_FOR) else {
            return;
        };
        let mut cool = self.cool.lock().unwrap_or_else(PoisonError::into_inner);
        if cool.len() >= COOLING_MAX {
            cool.retain(|_, at| now < *at);
        }
        if cool.len() < COOLING_MAX {
            // ALLOC: one entry a shard cooling, at most COOLING_MAX.
            cool.insert(shard.to_owned(), until);
        }
    }
}

/// Feeds a caller's sink and counts what it took.
struct Fed<'a> {
    inner: &'a mut dyn ChunkSink,
    bytes: u64,
    /// The caller's sink's own failure, told apart from a holder's.
    failed: Option<BlobError>,
}

impl ChunkSink for Fed<'_> {
    fn accept(&mut self, chunk: &[u8]) -> BlobResult<()> {
        if let Err(e) = self.inner.accept(chunk) {
            self.failed.get_or_insert_with(|| e.clone());
            return Err(e);
        }
        self.bytes = self.bytes.saturating_add(chunk.len() as u64);
        Ok(())
    }
}

/// The misses since a read's last byte, for the shard's cool-down.
#[derive(Clone, Copy)]
struct Misses {
    /// Whether any candidate missed since the last byte.
    any: bool,
    /// Whether every such miss was the transport's: the holder could not be
    /// reached, was busy, slow or failed (not one that does not hold it).
    all_transport: bool,
}

impl Misses {
    const NONE: Self = Self {
        any: false,
        all_transport: true,
    };

    fn add(&mut self, transport: bool) {
        self.any = true;
        self.all_transport &= transport;
    }
}

impl crate::local_copy::LocalCopies {
    /// Counts what a search open on an older commit did when no holder
    /// answered it.
    pub fn note_older_commit(&self, what: OlderCommit) {
        self.shared.peers.on_disks_reads.note_older(what);
    }

    /// Whether a failed search of `shard` (`index/n`) may look for a newer
    /// commit now: not while every holder just failed on the transport
    /// (its reads fail at once), and once a [`SHARD_COOL_FOR`] at most.
    #[must_use]
    pub fn older_retry_due(&self, shard: &str) -> bool {
        let reads = &self.shared.peers.on_disks_reads;
        let now = Instant::now();
        !reads.cooling(shard, now) && reads.retry_due(shard, now)
    }

    /// What reads of shards on node disks did; `None` while none was asked.
    #[must_use]
    pub fn on_disks_read_stats(&self) -> Option<OnDisksReadStats> {
        self.shared.peers.on_disks_reads.stats()
    }
}

impl PeerReads {
    /// Whether the extents of `key`, queued for shard `shard` (`index/n`),
    /// are of a shard this node opened on node disks under the key's uuid:
    /// the copier then copies them from peers only.
    pub(in crate::local_copy) fn copies_on_disks(&self, shard: &str, key: &str) -> bool {
        let Named::Shard(index, uuid, number) = named(key) else {
            return false;
        };
        self.on_disks_shard((index, uuid, number))
            .is_some_and(|named| named == shard)
    }

    /// Counts an extent copy of a shard on node disks no peer served.
    pub(in crate::local_copy) fn unserved_copy(&self) {
        add(&self.on_disks_reads.unserved_copies, 1);
    }

    /// The name (`index/n`) of the shard a blob key names by `index`,
    /// `uuid` and `number`, when this node opened it on node disks under
    /// that uuid; `None` for any other blob.
    pub(super) fn on_disks_shard(
        &self,
        (index, uuid, number): (&str, &str, &str),
    ) -> Option<String> {
        // ALLOC: one shard name a read that missed the local copies, short.
        let shard = format!("{index}/{number}");
        let opened = self.on_disks.get(&shard)?;
        (&*opened.uuid == uuid).then_some(shard)
    }

    /// Reads `range` of `key`, a blob of shard `shard` (`index/n`) on node
    /// disks, from holders only.
    pub(super) fn read_on_disks(
        &self,
        (shard, key, range): (&str, &str, ByteRange),
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let counters = &self.on_disks_reads;
        let ByteRange::From { start, len } = range else {
            add(&counters.whole, 1);
            return Err(BlobError::InvalidArgument(
                "a blob on node disks is read by ranges",
            ));
        };
        add(&counters.reads, 1);
        let now = Instant::now();
        if counters.cooling(shard, now) {
            add(&counters.cooling, 1);
            return Err(BlobError::NoHolder);
        }
        let ids = self.ordered(shard, key, now);
        let source = self.source.get();
        let until = now.checked_add(ON_DISKS_BUDGET).unwrap_or(now);
        let end = start.saturating_add(len);
        let mut fed = Fed {
            inner: sink,
            bytes: 0,
            failed: None,
        };
        let mut object_len = 0u64;
        // The holder asked now, whether it gave bytes in this read, and the
        // misses since the last byte.
        let mut at_holder = 0usize;
        let mut served_here = false;
        let mut misses = Misses::NONE;
        // Whether the call carries on where an extent ended.
        let mut carrying = false;
        loop {
            let at = start.saturating_add(fed.bytes);
            if at >= end {
                break;
            }
            let (Some(id), Some(source)) = (ids.get(at_holder), source) else {
                return Err(self.unanswered(shard, misses));
            };
            if Instant::now() >= until {
                return Err(self.unanswered(shard, misses));
            }
            let Some(store) = source.on_disks_store(id) else {
                return Err(self.unanswered(shard, misses));
            };
            let piece = end.saturating_sub(at).min(MAX_READ_THROUGH);
            add(&counters.calls, 1);
            if carrying {
                add(&counters.carried, 1);
            }
            let before = fed.bytes;
            let asked = Instant::now();
            let answer = store.get(
                key,
                ByteRange::From {
                    start: at,
                    len: piece,
                },
                buf,
                &mut fed,
            );
            let took = fed.bytes.saturating_sub(before);
            add(&counters.bytes, took);
            if let Some(own) = fed.failed.take() {
                return Err(own);
            }
            if took > 0 {
                served_here = true;
                misses = Misses::NONE;
            }
            match answer {
                Ok(out) if took > 0 => {
                    object_len = object_len.max(out.object_len);
                    // Its extent ends here: asked again from that byte.
                    carrying = took < piece;
                    continue;
                }
                Ok(_) => {
                    // A holder that served this read's bytes up to its
                    // extent's end is not cooled for the blob.
                    if !served_here {
                        note(&self.read_misses, id, Some(key), NOT_FOUND_FOR);
                    }
                    misses.add(false);
                }
                Err(e) => misses.add(self.missed_by(id, key, &e, (asked.elapsed(), served_here))),
            }
            carrying = fed.bytes > 0;
            add(&counters.missed, 1);
            served_here = false;
            at_holder = at_holder.saturating_add(1);
        }
        Ok(GetOutcome {
            object_len: object_len.max(start.saturating_add(fed.bytes)),
            bytes: fed.bytes,
        })
    }

    /// The candidates for shard `shard`, in the source's order, those
    /// cooling down for this blob or for every shard after the others.
    fn ordered(&self, shard: &str, key: &str, now: Instant) -> Vec<String> {
        let Some(source) = self.source.get() else {
            return Vec::new();
        };
        let Ok(found) = source.read_peers(shard) else {
            return Vec::new();
        };
        let misses = super::lock(&self.read_misses);
        let (ready, cooling): (Vec<String>, Vec<String>) = found
            .ids
            .into_iter()
            .partition(|id| !misses.missed(id, shard, now) && !misses.missed(id, key, now));
        drop(misses);
        // ALLOC: the candidates, a few a read.
        ready.into_iter().chain(cooling).collect()
    }

    /// Remembers why holder `id` did not answer `key` after `took`: one
    /// that does not hold it is not asked for that blob a while (unless it
    /// `served` this read's earlier bytes), a busy, slow or failing one for
    /// any. Whether the miss was the transport's.
    fn missed_by(
        &self,
        id: &str,
        key: &str,
        error: &BlobError,
        (took, served): (Duration, bool),
    ) -> bool {
        let (scope, wait, transport) = match error {
            BlobError::NotFound | BlobError::InvalidRange => {
                if served {
                    return false;
                }
                (Some(key), NOT_FOUND_FOR, false)
            }
            BlobError::Throttled | BlobError::Busy => (None, BUSY_FOR, true),
            BlobError::Unavailable if took >= call_allowance(0) => (None, SLOW_FOR, true),
            _ => (None, FAILED_FOR, true),
        };
        note(&self.read_misses, id, scope, wait);
        transport
    }

    /// Counts a read no holder answered, and cools its shard when every
    /// candidate asked since its last byte failed on the transport.
    fn unanswered(&self, shard: &str, misses: Misses) -> BlobError {
        let counters = &self.on_disks_reads;
        add(&counters.unanswered, 1);
        if misses.any && misses.all_transport {
            counters.cool_down(shard, Instant::now());
        }
        BlobError::NoHolder
    }
}
