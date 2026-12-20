//! Peer read-through (docs/specs/ebs-holder-routing): a search's ranged
//! read that misses this node's local copies asks one same-zone peer
//! likely to hold the shard, with a short deadline, before S3.
//!
//! The shard comes from the blob key alone, so the miss path takes no lock
//! but the peer misses' own: never `Named`'s, which is held across file
//! deletes and fsyncs. A peer that answers NotFound, busy or unavailable
//! sends the read to S3 at once; one that runs past the deadline is noted
//! slow. S3 is asked once, through the store below, never stacked on a
//! peer's hedge. The peer's bytes never enter the extent index or the
//! disk: the copier fills those.
//!
//! While read-through is off the same lookup runs as a shadow: it counts
//! the misses a candidate not cooling down would have been asked for, and
//! calls no peer.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_blob::meter::Meter;
use oss_blob::register::{RegisterRead, SwapOutcome};
use oss_blob::{
    BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, ChunkSource, CreateOutcome, GetOutcome,
    ListPage, ObjectMeta,
};

use super::super::Shared;
use super::{Miss, PeerReads, SLOW_FOR, lock, note as cool, remember};

/// How long a search's read waits for a peer before S3: a constant until
/// measured (docs/specs/ebs-holder-routing H3).
pub const READ_DEADLINE: Duration = Duration::from_millis(25);

/// The longest range asked of a peer: one peer call, whatever the read's
/// buffer (the read store asks the whole range in one call).
pub const MAX_READ_THROUGH: u64 = 1 << 20;

/// How long a peer that held a read's blob only in part is not asked for
/// that blob again (it is still asked for the shard's other blobs).
const CROSSING_FOR: Duration = Duration::from_secs(60);

// The read store asks a read in one call only up to the transport's bound.
const _: () = assert!(MAX_READ_THROUGH <= oss_transport::actions::blob::MAX_BLOB_READ_BYTES as u64);

/// Reads longer than this are counted apart, to see whether the deadline
/// holds for them.
pub const LARGE_READ: u64 = 64 << 10;

/// What searches' reads missing the local copies did with peers since the
/// node started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadStats {
    /// Reads a peer was asked for.
    pub asked: u64,
    /// Reads a peer answered: each one S3 GET avoided.
    pub hits: u64,
    /// Bytes peers answered.
    pub bytes: u64,
    /// Peers that did not hold the range.
    pub not_found: u64,
    /// Peers that were busy.
    pub busy: u64,
    /// Peers that ran past [`READ_DEADLINE`].
    pub timed_out: u64,
    /// Peers that failed otherwise, before the deadline.
    pub failed: u64,
    /// Reads whose candidates were all cooling down after a miss.
    pub cooling: u64,
    /// Reads with no peer because this node names no zone.
    pub no_zone: u64,
    /// Reads whose candidates were all in other zones.
    pub other_zone: u64,
    /// Reads with no candidate at all.
    pub no_candidate: u64,
    /// Reads that would have asked a peer had read-through been on.
    pub shadow: u64,
    /// Reads of a node pack, whose key names no shard: always S3.
    pub packs: u64,
    /// Reads of a shard's blob longer than one peer call (a whole GET, or
    /// past 1 MiB): always S3.
    pub long: u64,
    /// Reads a peer held only part of (its extent ends first): S3, and the
    /// peer is not cooled, since it may hold the rest of the shard.
    pub crossing: u64,
    /// Of `asked`, reads longer than [`LARGE_READ`].
    pub large_asked: u64,
    /// Of `hits`, reads longer than [`LARGE_READ`].
    pub large_hits: u64,
    /// Of `timed_out`, reads longer than [`LARGE_READ`].
    pub large_timed_out: u64,
}

impl ReadStats {
    /// The stats as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one short object a stats call.
        format!(
            "{{\"asked\":{},\"hits\":{},\"bytes\":{},\"s3_gets_avoided\":{},\"not_found\":{},\"busy\":{},\"timed_out\":{},\"failed\":{},\"cooling\":{},\"no_zone\":{},\"other_zone\":{},\"no_candidate\":{},\"shadow\":{},\"packs\":{},\"long\":{},\"crossing\":{},\"large_asked\":{},\"large_hits\":{},\"large_timed_out\":{}}}",
            self.asked,
            self.hits,
            self.bytes,
            self.hits,
            self.not_found,
            self.busy,
            self.timed_out,
            self.failed,
            self.cooling,
            self.no_zone,
            self.other_zone,
            self.no_candidate,
            self.shadow,
            self.packs,
            self.long,
            self.crossing,
            self.large_asked,
            self.large_hits,
            self.large_timed_out
        )
    }
}

/// The counters behind [`ReadStats`].
#[derive(Default)]
pub(super) struct ReadCounters {
    asked: AtomicU64,
    hits: AtomicU64,
    bytes: AtomicU64,
    not_found: AtomicU64,
    busy: AtomicU64,
    timed_out: AtomicU64,
    failed: AtomicU64,
    cooling: AtomicU64,
    no_zone: AtomicU64,
    other_zone: AtomicU64,
    no_candidate: AtomicU64,
    shadow: AtomicU64,
    packs: AtomicU64,
    long: AtomicU64,
    crossing: AtomicU64,
    large_asked: AtomicU64,
    large_hits: AtomicU64,
    large_timed_out: AtomicU64,
}

fn add(counter: &AtomicU64, n: u64) {
    counter.fetch_add(n, Ordering::Relaxed);
}

impl ReadCounters {
    /// The stats; `None` while every counter is 0.
    pub(super) fn stats(&self) -> Option<ReadStats> {
        let get = |n: &AtomicU64| n.load(Ordering::Relaxed);
        let stats = ReadStats {
            asked: get(&self.asked),
            hits: get(&self.hits),
            bytes: get(&self.bytes),
            not_found: get(&self.not_found),
            busy: get(&self.busy),
            timed_out: get(&self.timed_out),
            failed: get(&self.failed),
            cooling: get(&self.cooling),
            no_zone: get(&self.no_zone),
            other_zone: get(&self.other_zone),
            no_candidate: get(&self.no_candidate),
            shadow: get(&self.shadow),
            packs: get(&self.packs),
            long: get(&self.long),
            crossing: get(&self.crossing),
            large_asked: get(&self.large_asked),
            large_hits: get(&self.large_hits),
            large_timed_out: get(&self.large_timed_out),
        };
        (stats != ReadStats::default()).then_some(stats)
    }
}

/// What a blob key names.
#[derive(Debug, PartialEq, Eq)]
pub(in crate::local_copy) enum Named<'a> {
    /// A blob of a shard's term container: its index, uuid and shard
    /// number.
    Shard(&'a str, &'a str, &'a str),
    /// A node pack's blob.
    Pack,
    /// Anything else.
    Other,
}

/// What `key` names, from its spelling alone (crates/format/src/keys.rs):
/// `{base}segments/<index>#<uuid>#<shard>/t=<term>/<blob>`, where a packed
/// blob's name may hold `/`, or `{base}packs/<node>/e=<epoch>/<ordinal>`.
pub(in crate::local_copy) fn named(key: &str) -> Named<'_> {
    const ROOT: &str = "segments/";
    let mut from = 0;
    while let Some(at) = key.get(from..).and_then(|rest| rest.find(ROOT)) {
        let at = from.saturating_add(at);
        let rooted = at == 0 || key.as_bytes().get(at.saturating_sub(1)) == Some(&b'/');
        let rest = key.get(at.saturating_add(ROOT.len())..).unwrap_or("");
        if rooted && let Some(named) = shard_blob(rest) {
            return named;
        }
        from = at.saturating_add(1);
    }
    let mut parts = key.rsplitn(4, '/');
    if let (Some(_), Some(epoch), Some(_), Some(root)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
        && epoch.starts_with("e=")
        && (root == "packs" || root.ends_with("/packs"))
    {
        return Named::Pack;
    }
    Named::Other
}

/// The shard of `rest`, a key past its `segments/`: `<index>#<uuid>#<shard>`
/// then `/t=<term>/` and a non-empty blob name.
fn shard_blob(rest: &str) -> Option<Named<'_>> {
    let (owner, rest) = rest.split_once('/')?;
    let (term, blob) = rest.split_once('/')?;
    if !term.starts_with("t=") || blob.is_empty() {
        return None;
    }
    let mut fields = owner.split('#');
    match (fields.next(), fields.next(), fields.next(), fields.next()) {
        (Some(index), Some(uuid), Some(shard), None)
            if !index.is_empty()
                && !uuid.is_empty()
                && !shard.is_empty()
                && shard.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Some(Named::Shard(index, uuid, shard))
        }
        _ => None,
    }
}

/// Counts the bytes a sink took, so a failed peer read falls back to S3
/// only while the caller has seen nothing, and notes a refusal of the
/// sink's own, which is no fault of the peer's.
struct Counted<'a> {
    inner: &'a mut dyn ChunkSink,
    bytes: u64,
    refused: bool,
}

impl ChunkSink for Counted<'_> {
    fn accept(&mut self, chunk: &[u8]) -> BlobResult<()> {
        self.bytes = self.bytes.saturating_add(chunk.len() as u64);
        let accepted = self.inner.accept(chunk);
        self.refused |= accepted.is_err();
        accepted
    }
}

impl PeerReads {
    /// Reads `range` of `key` of shard `shard` from a peer when
    /// read-through is on and a candidate is not cooling down; `None` when
    /// none answered and the caller has seen no byte (S3 next).
    fn read_through(
        &self,
        (shard, key, range): (&str, &str, ByteRange),
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> Option<BlobResult<GetOutcome>> {
        let source = self.source.get()?;
        let reads = &self.reads;
        let found = match source.read_peers(shard) {
            Ok(found) => found,
            Err(super::NoPeer::Off) => return None,
            Err(super::NoPeer::NoZone) => return note(&reads.no_zone),
            Err(super::NoPeer::OtherZone) => return note(&reads.other_zone),
            Err(super::NoPeer::Unknown) => return note(&reads.no_candidate),
        };
        let now = Instant::now();
        let Some(id) = found.ids.iter().find(|id| {
            let mine = lock(&self.read_misses);
            !self.missed(id, shard, now)
                && !mine.missed(id, shard, now)
                && !mine.missed(id, key, now)
        }) else {
            return note(&reads.cooling);
        };
        if !found.on {
            return note(&reads.shadow);
        }
        let store = source.read_store(id)?;
        let large = matches!(range, ByteRange::From { len, .. } if len > LARGE_READ);
        let large_add = |counter: &AtomicU64| {
            if large {
                add(counter, 1);
            }
        };
        add(&reads.asked, 1);
        large_add(&reads.large_asked);
        let mut counted = Counted {
            inner: sink,
            bytes: 0,
            refused: false,
        };
        let started = Instant::now();
        match store.get(key, range, buf, &mut counted) {
            Ok(out) => {
                add(&reads.hits, 1);
                large_add(&reads.large_hits);
                add(&reads.bytes, out.bytes);
                Some(Ok(out))
            }
            Err(e) => {
                let misses = &self.read_misses;
                if counted.refused || matches!(e, BlobError::InvalidArgument(_)) {
                    // The caller's own refusal or argument: no peer's fault.
                } else if matches!(e, BlobError::InvalidRange) {
                    // Held only in part: the peer may hold the rest of the
                    // shard, so only this blob is not asked of it a while.
                    add(&reads.crossing, 1);
                    cool(misses, id, Some(key), CROSSING_FOR);
                } else if matches!(e, BlobError::Unavailable) && started.elapsed() >= READ_DEADLINE
                {
                    add(&reads.timed_out, 1);
                    large_add(&reads.large_timed_out);
                    cool(misses, id, None, SLOW_FOR);
                } else {
                    let counter = match remember(misses, id, shard, &e) {
                        Miss::NotFound => &reads.not_found,
                        Miss::Busy => &reads.busy,
                        Miss::Failed => &reads.failed,
                    };
                    add(counter, 1);
                }
                // Bytes the caller took cannot be taken back.
                (counted.bytes > 0).then_some(Err(e))
            }
        }
    }
}

/// Counts one read on `counter`; S3 answers it.
fn note(counter: &AtomicU64) -> Option<BlobResult<GetOutcome>> {
    add(counter, 1);
    None
}

/// The store below the local copies: a shard's ranged read asked of a peer
/// first while read-through is on, then `remote`; everything else straight
/// to `remote`, whose meter it is.
pub(in crate::local_copy) struct PeerFirst {
    remote: Arc<dyn BlobStore>,
    shared: Arc<Shared>,
}

impl PeerFirst {
    /// Peers first over `remote`, with the misses and counters of `shared`.
    pub(in crate::local_copy) fn new(remote: Arc<dyn BlobStore>, shared: Arc<Shared>) -> Self {
        Self { remote, shared }
    }

    /// The peer's answer to `range` of `key`, when one is asked and gives
    /// one; `None` sends the read to the remote.
    fn peer(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> Option<BlobResult<GetOutcome>> {
        // A whole GET is never asked of a peer: counted as too long.
        let len = match range {
            ByteRange::From { len, .. } => len,
            ByteRange::Full => u64::MAX,
        };
        let reads = &self.shared.peers;
        if len == 0 || reads.source.get().is_none() {
            return None;
        }
        let (index, number) = match named(key) {
            Named::Shard(index, _, number) => (index, number),
            // A whole GET of a pack is not a read a peer could serve.
            Named::Pack if len == u64::MAX => return None,
            Named::Pack => return note(&reads.reads.packs),
            Named::Other => return None,
        };
        // One peer call answers it whole, or not at all: the read store asks
        // the range in one call, held whole before the sink sees a byte.
        if len > MAX_READ_THROUGH {
            return note(&reads.reads.long);
        }
        // ALLOC: one shard name a read that missed the local copies, short.
        let shard = format!("{index}/{number}");
        reads.read_through((&shard, key, range), buf, sink)
    }
}

impl BlobStore for PeerFirst {
    fn meter(&self) -> &Meter {
        self.remote.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        // A shard on node disks has no copy below: holders only.
        if let Named::Shard(index, uuid, number) = named(key)
            && let Some(shard) = self.shared.peers.on_disks_shard((index, uuid, number))
        {
            return self
                .shared
                .peers
                .read_on_disks((&shard, key, range), buf, sink);
        }
        if let Some(answer) = self.peer(key, range, buf, sink) {
            return answer;
        }
        self.remote.get(key, range, buf, sink)
    }

    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> BlobResult<()> {
        self.remote.put(key, body, buf)
    }

    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        self.remote.create_if_absent(key, body, buf)
    }

    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        self.remote.head(key)
    }

    fn age_millis(&self, key: &str) -> BlobResult<Option<u64>> {
        self.remote.age_millis(key)
    }

    fn delete(&self, key: &str) -> BlobResult<()> {
        self.remote.delete(key)
    }

    fn delete_many(&self, keys: &[&str]) -> BlobResult<()> {
        self.remote.delete_many(keys)
    }

    // LIST: forwarded to the remote, one page per call, as the caller asked.
    fn list_prefix(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: the caller's one page, sent to the remote.
        self.remote
            .list_prefix(prefix, start_after, max_keys, visit)
    }

    // LIST: forwarded to the remote, one page per call, as the caller asked.
    fn list_children(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_children: usize,
        visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        // LIST: the caller's one page, sent to the remote.
        self.remote
            .list_children(prefix, start_after, max_children, visit)
    }

    fn read_register(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.remote.read_register(key, buf)
    }

    fn swap_register(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.remote.swap_register(key, expected, value)
    }

    fn create_register(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.remote.create_register(key, value)
    }

    fn delete_register(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.remote.delete_register(key, expected)
    }

    fn validate_key(&self, key: &str) -> BlobResult<()> {
        self.remote.validate_key(key)
    }
}

#[cfg(test)]
#[path = "read_through_tests.rs"]
mod tests;
