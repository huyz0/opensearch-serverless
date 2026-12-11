//! A holder's copy of an `ebs` commit from the nodes its asker named
//! (docs/specs/ebs-accept, EA-ii-c design): same-zone sources first, then
//! the rest in the asker's order; never the object store. Each call asks
//! at most [`MAX_BLOB_READ_BYTES`], whose answer arrives whole before a
//! byte is handed on, so a source failing between calls leaves the next
//! source to carry on from the same byte. A source's answer ends where its
//! own extent ends, so a run cut differently from the source's extents is
//! read across them. A miss or a busy source is passed over for that
//! range only; a source that fails is not asked again by this ask.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse, MAX_BLOB_READ_BYTES};

use crate::peer_blob::BlobPeer;

/// How long one read of a named source waits: a 1 MiB answer across a
/// zone, with room for a busy source.
pub const HOLD_DEADLINE: std::time::Duration = std::time::Duration::from_secs(2);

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
}

/// The sources of one ask, best first.
pub(super) struct NamedPeers<'a> {
    sources: Vec<Arc<dyn BlobPeer>>,
    /// Sources that failed in this ask: not asked again by it.
    failed: Vec<AtomicBool>,
    counts: &'a PeerHoldCounts,
    /// Whether a range found no source.
    exhausted: AtomicBool,
}

impl<'a> NamedPeers<'a> {
    /// The sources `ids` names that `dial` reaches, same-zone ones first,
    /// otherwise in the asker's order.
    pub(super) fn new(ids: &[String], dial: &Dial, counts: &'a PeerHoldCounts) -> Self {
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
        }
    }

    /// Whether some range of this ask found no source.
    pub(super) fn exhausted(&self) -> bool {
        self.exhausted.load(Ordering::Relaxed)
    }

    /// Reads `[at, at + want)` from the first source that holds `at`,
    /// handing the bytes to `sink`; the bytes read, or `None` when no
    /// source held it.
    fn piece(
        &self,
        ask: &mut BlobReadRequest,
        (at, want): (u64, u32),
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<Option<u64>> {
        ask.start = at;
        ask.len = want;
        for (i, source) in self.sources.iter().enumerate() {
            if self
                .failed
                .get(i)
                .is_some_and(|f| f.load(Ordering::Relaxed))
            {
                continue;
            }
            let mut got = 0u64;
            let mut sunk: Option<BlobError> = None;
            let read = source.read(ask, &mut |answer| match answer {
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
            match read {
                Ok(()) if got > 0 => {
                    self.counts.calls.fetch_add(1, Ordering::Relaxed);
                    self.counts.bytes.fetch_add(got, Ordering::Relaxed);
                    return Ok(Some(got));
                }
                // Not held there, or the source's lane busy: the next
                // source, this one kept for other ranges.
                Ok(()) | Err(BlobError::NotFound | BlobError::Throttled) => {
                    self.counts.misses.fetch_add(1, Ordering::Relaxed);
                }
                Err(_) => {
                    self.counts.misses.fetch_add(1, Ordering::Relaxed);
                    if let Some(f) = self.failed.get(i) {
                        f.store(true, Ordering::Relaxed);
                    }
                }
            }
        }
        Ok(None)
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
                Some(got) => at = at.saturating_add(got),
                None => {
                    self.exhausted.store(true, Ordering::Relaxed);
                    self.counts.exhausted.fetch_add(1, Ordering::Relaxed);
                    return Err(BlobError::NotFound);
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
mod tests {
    // ARITH: test offsets are small; an overflow panics the test.
    #![allow(clippy::arithmetic_side_effects)]

    use super::*;

    /// How a source answers besides what it holds.
    #[derive(Clone, Copy, PartialEq)]
    enum Mode {
        Serves,
        Down,
        Busy,
        /// One byte more than asked.
        OverAnswers,
    }

    /// A source holding extents of one blob: (start, bytes) each.
    struct Source {
        extents: Vec<(u64, Vec<u8>)>,
        mode: Mode,
        calls: AtomicU64,
    }

    impl Source {
        fn holding(extents: Vec<(u64, Vec<u8>)>) -> Arc<Self> {
            Self::answering(extents, Mode::Serves)
        }

        fn answering(extents: Vec<(u64, Vec<u8>)>, mode: Mode) -> Arc<Self> {
            Arc::new(Self {
                extents,
                mode,
                calls: AtomicU64::new(0),
            })
        }

        fn down() -> Arc<Self> {
            Self::answering(Vec::new(), Mode::Down)
        }
    }

    impl BlobPeer for Source {
        fn read(
            &self,
            ask: &BlobReadRequest,
            answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
        ) -> BlobResult<()> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            match self.mode {
                Mode::Down => return Err(BlobError::Unavailable),
                Mode::Busy => return Err(BlobError::Throttled),
                Mode::Serves | Mode::OverAnswers => {}
            }
            let held = self.extents.iter().find(|(start, bytes)| {
                *start <= ask.start && ask.start < start + bytes.len() as u64
            });
            let Some((start, bytes)) = held else {
                return answer(BlobReadResponse::NotFound);
            };
            let end = start + bytes.len() as u64;
            let from = (ask.start - start) as usize;
            let more = u64::from(self.mode == Mode::OverAnswers);
            let to = (ask.start + u64::from(ask.len) + more).min(end) - start;
            answer(BlobReadResponse::Found {
                object_len: end,
                bytes: &bytes[from..to as usize],
            })
        }
    }

    fn body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn dial(sources: Vec<(&'static str, Arc<Source>, bool)>) -> Dial {
        Box::new(move |id: &str| {
            sources
                .iter()
                .find(|(name, _, _)| *name == id)
                .map(|(_, s, same)| (Arc::clone(s) as Arc<dyn BlobPeer>, *same))
        })
    }

    fn read(named: &NamedPeers<'_>, start: u64, len: u64) -> BlobResult<Vec<u8>> {
        let mut out = Vec::new();
        named.get_range(
            "k",
            ByteRange::From { start, len },
            &mut [0u8; 4096],
            &mut |chunk: &[u8]| {
                out.extend_from_slice(chunk);
                Ok(())
            },
        )?;
        Ok(out)
    }

    fn ids(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    // docs/specs/ebs-accept AC-6
    #[test]
    fn a_run_is_read_across_a_sources_extents_same_zone_first() {
        let all = body(3 << 20);
        // The writer holds the blob in two extents cut at 1.5 MiB.
        let cut = 3 << 19;
        let writer = Source::holding(vec![
            (0, all[..cut].to_vec()),
            (cut as u64, all[cut..].to_vec()),
        ]);
        let near = Source::holding(vec![(0, all.clone())]);
        let counts = PeerHoldCounts::default();
        let dialed = dial(vec![
            ("w", Arc::clone(&writer), false),
            ("near", Arc::clone(&near), true),
        ]);
        let named = NamedPeers::new(&ids(&["w", "near", "gone"]), &dialed, &counts);
        assert_eq!(read(&named, 0, all.len() as u64).unwrap(), all);
        assert_eq!(writer.calls.load(Ordering::Relaxed), 0, "same zone first");
        // The writer alone: its extent ends are crossed, not refused.
        let named = NamedPeers::new(&ids(&["w"]), &dialed, &counts);
        assert_eq!(
            read(&named, 1_000, 2 << 20).unwrap(),
            all[1_000..(2 << 20) + 1_000]
        );
        assert!(!named.exhausted());
        // Stopped short at the 1.5 MiB cut, then carried on from it.
        assert_eq!(writer.calls.load(Ordering::Relaxed), 3);
        assert_eq!(near.calls.load(Ordering::Relaxed), 3);
        assert_eq!(counts.bytes.load(Ordering::Relaxed), 5 << 20);
        assert_eq!(counts.misses.load(Ordering::Relaxed), 0);
    }

    // docs/specs/ebs-accept AC-6
    #[test]
    fn a_failing_or_missing_source_hands_over_and_none_is_exhausted() {
        let all = body(10_000);
        let down = Source::down();
        let empty = Source::holding(Vec::new());
        let full = Source::holding(vec![(0, all.clone())]);
        let counts = PeerHoldCounts::default();
        let dialed = dial(vec![
            ("down", Arc::clone(&down), true),
            ("empty", Arc::clone(&empty), true),
            ("full", Arc::clone(&full), false),
        ]);
        let named = NamedPeers::new(&ids(&["down", "empty", "full"]), &dialed, &counts);
        assert_eq!(read(&named, 0, 10_000).unwrap(), all);
        assert_eq!(read(&named, 0, 10_000).unwrap(), all);
        assert_eq!(
            down.calls.load(Ordering::Relaxed),
            1,
            "failed: not asked again"
        );
        assert_eq!(
            empty.calls.load(Ordering::Relaxed),
            2,
            "a miss is per range"
        );
        let named = NamedPeers::new(&ids(&["down", "empty"]), &dialed, &counts);
        assert_eq!(read(&named, 0, 10), Err(BlobError::NotFound));
        assert!(named.exhausted());
        assert_eq!(counts.exhausted.load(Ordering::Relaxed), 1);
    }

    // docs/specs/ebs-accept AC-6
    #[test]
    fn a_sink_failure_is_never_carried_on_by_another_source() {
        let all = body(10_000);
        let one = Source::holding(vec![(0, all.clone())]);
        let two = Source::holding(vec![(0, all)]);
        let counts = PeerHoldCounts::default();
        let dialed = dial(vec![
            ("one", Arc::clone(&one), true),
            ("two", Arc::clone(&two), true),
        ]);
        let named = NamedPeers::new(&ids(&["one", "two"]), &dialed, &counts);
        let got = named.get_range(
            "k",
            ByteRange::From {
                start: 0,
                len: 10_000,
            },
            &mut [0u8; 1024],
            &mut |_: &[u8]| Err(BlobError::Unavailable),
        );
        assert_eq!(got.map(|o| o.bytes), Err(BlobError::Unavailable));
        assert_eq!(two.calls.load(Ordering::Relaxed), 0, "no second source");
    }

    // docs/specs/ebs-accept AC-6
    #[test]
    fn a_busy_source_is_kept_and_one_breaking_the_protocol_is_dropped() {
        let all = body(10_000);
        let busy = Source::answering(vec![(0, all.clone())], Mode::Busy);
        let over = Source::answering(vec![(0, all.clone())], Mode::OverAnswers);
        let full = Source::holding(vec![(0, all.clone())]);
        let counts = PeerHoldCounts::default();
        let dialed = dial(vec![
            ("busy", Arc::clone(&busy), true),
            ("over", Arc::clone(&over), true),
            ("full", Arc::clone(&full), true),
        ]);
        let named = NamedPeers::new(&ids(&["busy", "over", "busy", "full"]), &dialed, &counts);
        assert_eq!(read(&named, 0, 5_000).unwrap(), all[..5_000]);
        assert_eq!(read(&named, 5_000, 5_000).unwrap(), all[5_000..]);
        assert_eq!(
            busy.calls.load(Ordering::Relaxed),
            2,
            "busy: asked again, once a range"
        );
        assert_eq!(
            over.calls.load(Ordering::Relaxed),
            1,
            "over-answered: dropped"
        );
        assert_eq!(full.calls.load(Ordering::Relaxed), 2);
        assert_eq!(counts.misses.load(Ordering::Relaxed), 3);
        assert_eq!(counts.bytes.load(Ordering::Relaxed), 10_000);
    }
}
