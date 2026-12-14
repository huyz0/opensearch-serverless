//! A holder's copy of an `ebs` commit from the nodes its asker named
//! (docs/specs/ebs-accept, EA-ii-c design): same-zone sources first, then
//! the rest in the asker's order; never the object store. Each call asks
//! at most [`MAX_BLOB_READ_BYTES`], whose answer arrives whole before a
//! byte is handed on, so a source failing between calls leaves the next
//! source to carry on from the same byte. A source's answer ends where its
//! own extent ends, so a run cut differently from the source's extents is
//! read across them. A miss or a busy source is passed over for that
//! range only, a busy one asked again after a pause while the ask has
//! time; a source that fails is not asked again by this ask. No call waits
//! past the asker's deadline; an ask that names none (a drain's, or an
//! older asker's) waits at most 140 ms of pauses for each 1 MiB piece whose
//! sources stay busy, and each call at most [`HOLD_DEADLINE`].

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse, MAX_BLOB_READ_BYTES};

use crate::peer_blob::BlobPeer;

/// How long one read of a named source waits: a 1 MiB answer across a
/// zone, with room for a busy source.
pub const HOLD_DEADLINE: Duration = Duration::from_secs(2);

/// How many more passes over the sources a range gets when one was busy.
const BUSY_ROUNDS: u32 = 3;

/// The pause before the first pass over busy sources; doubled each pass.
const BUSY_PAUSE: Duration = Duration::from_millis(20);

/// One source node: how to reach it, and whether it is in this node's
/// zone. `None` for this node itself or a node with no live lease.
pub type Dialed = Option<(Arc<dyn BlobPeer>, bool)>;

/// Reaches a source node by id.
pub type Dial = Box<dyn Fn(&str) -> Dialed + Send + Sync>;

/// What copies from named sources did since start.
#[derive(Debug, Default)]
pub struct PeerHoldCounts {
    /// Calls that brought bytes.
    pub calls: AtomicU64,
    /// Bytes brought.
    pub bytes: AtomicU64,
    /// Calls a source answered without the bytes, or failed.
    pub misses: AtomicU64,
    /// Ranges no source held.
    pub exhausted: AtomicU64,
    /// Pauses before another pass over busy sources.
    pub pauses: AtomicU64,
}

impl PeerHoldCounts {
    /// The `peer_hold` object of the `serverless_copies` section, `None`
    /// until a copy from named sources was tried.
    #[must_use]
    pub fn json(&self) -> Option<String> {
        let fields = [
            ("calls", self.calls.load(Ordering::Relaxed)),
            ("bytes", self.bytes.load(Ordering::Relaxed)),
            ("misses", self.misses.load(Ordering::Relaxed)),
            ("exhausted", self.exhausted.load(Ordering::Relaxed)),
            ("pauses", self.pauses.load(Ordering::Relaxed)),
        ];
        if fields.iter().all(|(_, n)| *n == 0) {
            return None;
        }
        let [
            (_, calls),
            (_, bytes),
            (_, misses),
            (_, exhausted),
            (_, pauses),
        ] = fields;
        // ALLOC: one small object a stats call.
        Some(format!(
            r#"{{"calls":{calls},"bytes":{bytes},"misses":{misses},"exhausted":{exhausted},"pauses":{pauses}}}"#
        ))
    }
}

/// The sources of one ask, best first.
pub(super) struct NamedPeers<'a> {
    sources: Vec<Arc<dyn BlobPeer>>,
    /// Sources that failed in this ask: not asked again by it.
    failed: Vec<AtomicBool>,
    counts: &'a PeerHoldCounts,
    /// Whether a range found no source.
    exhausted: AtomicBool,
    /// When the asker stops waiting, if it said.
    until: Option<Instant>,
    /// Whether the ask's time ran out.
    expired: AtomicBool,
    /// Whether a range's sources stayed busy through every pass.
    busy: AtomicBool,
}

/// What one read of a source came to.
enum Read {
    /// Bytes, this many.
    Got(u64),
    /// Not held there: the source is kept for other ranges.
    Miss,
    /// Its lane full: asked again in a later pass.
    Busy,
    /// Failed or broke the protocol: not asked again by this ask.
    Drop,
}

/// What one range's passes over the sources came to.
enum Piece {
    /// Bytes, this many.
    Got(u64),
    /// No source holds it.
    NoSource,
    /// Sources hold it, perhaps, but stayed busy.
    Busy,
}

impl<'a> NamedPeers<'a> {
    /// The sources `ids` names that `dial` reaches, same-zone ones first,
    /// otherwise in the asker's order.
    pub(super) fn new(
        ids: &[String],
        dial: &Dial,
        (counts, until): (&'a PeerHoldCounts, Option<Instant>),
    ) -> Self {
        // ALLOC: at most MAX_CONFIRM_SOURCES sources an ask.
        let mut dialed: Vec<(Arc<dyn BlobPeer>, bool)> = ids
            .iter()
            .enumerate()
            // A repeated id is asked once.
            .filter(|(i, id)| !ids.iter().take(*i).any(|o| o == *id))
            .filter_map(|(_, id)| dial(id))
            .collect();
        // Stable: the asker's order within each zone class.
        dialed.sort_by_key(|(_, same_zone)| !*same_zone);
        // ALLOC: one flag a source.
        let failed = dialed.iter().map(|_| AtomicBool::new(false)).collect();
        Self {
            // ALLOC: at most MAX_CONFIRM_SOURCES sources an ask.
            sources: dialed.into_iter().map(|(peer, _)| peer).collect(),
            failed,
            counts,
            exhausted: AtomicBool::new(false),
            until,
            expired: AtomicBool::new(false),
            busy: AtomicBool::new(false),
        }
    }

    /// Whether the ask reaches no source at all.
    pub(super) fn is_empty(&self) -> bool {
        self.sources.is_empty()
    }

    /// Whether some range of this ask found no source.
    pub(super) fn exhausted(&self) -> bool {
        self.exhausted.load(Ordering::Relaxed)
    }

    /// Whether some range's sources stayed busy through every pass.
    pub(super) fn busy(&self) -> bool {
        self.busy.load(Ordering::Relaxed)
    }

    /// Whether the ask's time ran out before its runs were read.
    pub(super) fn expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }

    /// Reads `[at, at + want)` from the first source that holds `at`,
    /// handing the bytes to `sink`. Sources busy in a pass are asked again
    /// after a pause, at most [`BUSY_ROUNDS`] more passes, while the ask
    /// has time.
    ///
    /// # Errors
    ///
    /// [`BlobError::Busy`], marked expired, when the ask's time ran out
    /// first; the sink's own failure.
    fn piece(
        &self,
        ask: &mut BlobReadRequest,
        (at, want): (u64, u32),
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<Piece> {
        ask.start = at;
        ask.len = want;
        let mut pause = BUSY_PAUSE;
        for round in 0..=BUSY_ROUNDS {
            let mut busy = false;
            for (i, source) in self.sources.iter().enumerate() {
                let Some(failed) = self.failed.get(i) else {
                    continue;
                };
                if failed.load(Ordering::Relaxed) {
                    continue;
                }
                let within = self.left()?;
                match self.from(source.as_ref(), ask, (at, want, within), buf, sink)? {
                    Read::Got(got) => return Ok(Piece::Got(got)),
                    Read::Miss => {}
                    Read::Busy => busy = true,
                    Read::Drop => failed.store(true, Ordering::Relaxed),
                }
            }
            // A call cut short by the time left, or no time for the pause
            // before another pass: the deadline's doing, not the sources'.
            if self.out_of_time(Duration::ZERO) || (busy && self.out_of_time(pause)) {
                self.expired.store(true, Ordering::Relaxed);
                return Err(BlobError::Busy);
            }
            if !busy {
                return Ok(Piece::NoSource);
            }
            if round == BUSY_ROUNDS {
                break;
            }
            self.counts.pauses.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(pause);
            pause = pause.saturating_mul(2);
        }
        Ok(Piece::Busy)
    }

    /// Whether the ask has `room` or less left.
    fn out_of_time(&self, room: Duration) -> bool {
        self.until
            .is_some_and(|until| until.saturating_duration_since(Instant::now()) <= room)
    }

    /// The time the ask has left, [`HOLD_DEADLINE`] at most.
    ///
    /// # Errors
    ///
    /// [`BlobError::Busy`] once the ask's time is up, marked expired.
    fn left(&self) -> BlobResult<Duration> {
        let Some(until) = self.until else {
            return Ok(HOLD_DEADLINE);
        };
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            self.expired.store(true, Ordering::Relaxed);
            return Err(BlobError::Busy);
        }
        Ok(left.min(HOLD_DEADLINE))
    }

    /// One read of `source`, and what came of it.
    fn from(
        &self,
        source: &dyn BlobPeer,
        ask: &BlobReadRequest,
        (at, want, within): (u64, u32, Duration),
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<Read> {
        let mut got = 0u64;
        let mut sunk: Option<BlobError> = None;
        let read = source.read_within(ask, within, &mut |answer| match answer {
            BlobReadResponse::Found { object_len, bytes }
                if object_len > at && !bytes.is_empty() =>
            {
                let most = u64::from(want).min(object_len.saturating_sub(at));
                if bytes.len() as u64 > most {
                    return Err(BlobError::Protocol("peer sent more than asked"));
                }
                for chunk in bytes.chunks(buf.len().max(1)) {
                    if let Err(e) = sink.accept(chunk) {
                        sunk = Some(e.clone());
                        return Err(e);
                    }
                }
                got = bytes.len() as u64;
                Ok(())
            }
            // An answer that ends at or before the asked start, or brings
            // nothing, breaks the read protocol.
            BlobReadResponse::Found { .. } => {
                Err(BlobError::Protocol("peer answered no byte from the start"))
            }
            BlobReadResponse::NotFound | BlobReadResponse::PastEnd { .. } => {
                Err(BlobError::NotFound)
            }
        });
        // The sink's own failure is the copy's, never the source's: some
        // bytes may have reached it, so no other source carries on.
        if let Some(e) = sunk {
            return Err(e);
        }
        let outcome = match read {
            Ok(()) if got > 0 => {
                self.counts.calls.fetch_add(1, Ordering::Relaxed);
                self.counts.bytes.fetch_add(got, Ordering::Relaxed);
                return Ok(Read::Got(got));
            }
            // Not held there: the next source, this one kept for others.
            Ok(()) | Err(BlobError::NotFound) => Read::Miss,
            // Its lane full: the next source, this one asked again later.
            Err(BlobError::Throttled) => Read::Busy,
            Err(_) => Read::Drop,
        };
        self.counts.misses.fetch_add(1, Ordering::Relaxed);
        Ok(outcome)
    }
}

impl RangeSource for NamedPeers<'_> {
    /// The outcome's `object_len` is the end of the range.
    fn get_range(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let ByteRange::From { start, len } = range else {
            return Err(BlobError::InvalidArgument("a holder copies ranges"));
        };
        let end = start.checked_add(len).ok_or(BlobError::InvalidArgument(
            "a range past the largest offset",
        ))?;
        // ALLOC: one key a range, reused for every call.
        let mut ask = BlobReadRequest {
            key: key.to_owned(),
            ..BlobReadRequest::default()
        };
        let mut at = start;
        while at < end {
            let want = u32::try_from(end.saturating_sub(at))
                .unwrap_or(MAX_BLOB_READ_BYTES)
                .min(MAX_BLOB_READ_BYTES);
            match self.piece(&mut ask, (at, want), buf, sink)? {
                Piece::Got(got) => at = at.saturating_add(got),
                Piece::NoSource => {
                    self.exhausted.store(true, Ordering::Relaxed);
                    self.counts.exhausted.fetch_add(1, Ordering::Relaxed);
                    return Err(BlobError::NotFound);
                }
                Piece::Busy => {
                    self.busy.store(true, Ordering::Relaxed);
                    return Err(BlobError::Throttled);
                }
            }
        }
        Ok(GetOutcome {
            object_len: end,
            bytes: len,
        })
    }
}

#[cfg(test)]
#[path = "peer_hold_tests.rs"]
mod tests;
