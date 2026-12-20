//! A peer's run (docs/specs/ebs-quorum-writer W6): entries it lacks read
//! back from the own journal, then the new frame. Read on the peer's
//! worker thread, so a slow own journal never holds an append's window.

use std::ops::Range;
use std::sync::Arc;

use oss_quorum_log::{MAX_RUN_BYTES, MAX_RUN_ENTRIES, QuorumReplica, ReadRange, Refusal};

/// What a peer's run is built from.
pub(super) struct CatchUp {
    /// The own replica, read back from.
    pub(super) own: Arc<QuorumReplica>,
    /// The first entry the peer lacks.
    pub(super) from: u64,
    /// The window's entry.
    pub(super) ordinal: u64,
    /// The window's frame.
    pub(super) frame: Arc<[u8]>,
    /// How far behind the peer may be and still get the new frame.
    pub(super) lag_entries: u64,
}

/// What reading a peer's run gave.
pub(super) enum Planned {
    Run(Run),
    /// The journal no longer holds what the peer lacks: lost to the
    /// fragment until it is replaced.
    Trimmed,
    /// The journal could not be read now: try again shortly.
    Later,
}

/// A run for a peer, before it is sent.
pub(super) struct Run {
    pub(super) bytes: Vec<u8>,
    pub(super) frames: Vec<Range<usize>>,
    /// Entries before the window's, sent again.
    pub(super) resent: u64,
    /// Its last entry.
    pub(super) last: u64,
}

/// A peer's run from `from`: entries before `ordinal` read back from the
/// own journal, then the new frame if the run reaches it within its
/// bounds and the peer is within `lag_entries`.
pub(super) fn plan(writer: &str, epoch: u64, c: &CatchUp) -> Planned {
    let (own, from, ordinal, frame) = (&*c.own, c.from, c.ordinal, &*c.frame);
    // ALLOC: the run's bytes, at most MAX_RUN_BYTES.
    let mut bytes = Vec::new();
    // ALLOC: one range a frame, at most MAX_RUN_ENTRIES.
    let mut frames = Vec::new();
    let mut next = from;
    if from < ordinal {
        let room = MAX_RUN_ENTRIES.saturating_sub(1) as u64;
        let to = ordinal
            .saturating_sub(1)
            .min(from.saturating_add(room.saturating_sub(1)));
        let range = ReadRange {
            writer,
            epoch,
            from,
            to,
            max_bytes: MAX_RUN_BYTES.saturating_sub(frame.len()),
            headers: false,
        };
        let read = match own.read_live(&range, &mut bytes) {
            Ok(read) => read,
            Err(Refusal::Trimmed { .. } | Refusal::BelowStart { .. }) => return Planned::Trimmed,
            Err(_) => return Planned::Later,
        };
        for (at, (n, r)) in read.entries.into_iter().enumerate() {
            if n != from.saturating_add(at as u64) {
                return Planned::Later;
            }
            frames.push(r);
            next = n.saturating_add(1);
        }
        if frames.is_empty() {
            return Planned::Later;
        }
    }
    let resent = next.saturating_sub(from);
    let held: usize = frames.iter().map(|r| r.len()).sum();
    let fits = held.saturating_add(frame.len()) <= MAX_RUN_BYTES && frames.len() < MAX_RUN_ENTRIES;
    let close = ordinal.saturating_sub(from) <= c.lag_entries;
    if next == ordinal && fits && close {
        let at = bytes.len();
        bytes.extend_from_slice(frame);
        frames.push(at..bytes.len());
        next = ordinal.saturating_add(1);
    }
    Planned::Run(Run {
        bytes,
        frames,
        resent,
        last: next.saturating_sub(1),
    })
}
