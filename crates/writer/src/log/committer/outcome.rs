//! What an append's outcome does to its epoch: one table for every
//! backend (docs/specs/ebs-quorum-writer W1).
//!
//! | Outcome | shards tracked at the slot | `next` | epoch |
//! |---|---|---|---|
//! | [`Outcome::Landed`] | yes | slot + 1 | kept |
//! | [`Outcome::NotLanded`] | no | unchanged | ends |
//! | [`Outcome::Unknown`] `{ end: true }` | yes | unchanged | ends |
//! | [`Outcome::Unknown`] `{ end: false }` | yes | slot + 1 | kept |
//!
//! A slot that may hold the window counts its shards as unpublished
//! there, so the trim point does not pass it until those shards publish;
//! their callers saw the window fail, and the quorum log also caps the
//! trim it sends at the last add confirmed plus one (W6). The last row is the quorum
//! log's: the entry stays pending at its slot and is resent with the same
//! bytes, so the next window takes the slot after it.

use oss_format::ShardKey;

use super::Inner;
use crate::log::epochs::EpochState;

/// How one append ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The window is durable at its slot.
    Landed,
    /// The window is known not to be at its slot, which is closed to this
    /// writer.
    NotLanded,
    /// The window may be at its slot. With `end` the epoch is closed to
    /// this writer; without, the slot stays this window's.
    Unknown {
        /// Whether the epoch ends.
        end: bool,
    },
}

/// Applies `outcome` of the window aimed at `ordinal` of `epoch`, which
/// carried `shards`.
pub(crate) fn settle(
    inner: &mut Inner,
    epoch: u64,
    ordinal: u64,
    shards: impl IntoIterator<Item = ShardKey>,
    outcome: Outcome,
) {
    let mut ended = false;
    if let Some(state) = inner.epochs.get_mut(&epoch) {
        if outcome != Outcome::NotLanded {
            track(state, shards, ordinal);
        }
        match outcome {
            Outcome::Landed | Outcome::Unknown { end: false } => {
                state.next = ordinal.saturating_add(1);
            }
            Outcome::NotLanded | Outcome::Unknown { end: true } => {
                // The next window opens a new epoch.
                state.writing = false;
                ended = true;
            }
        }
    }
    if ended {
        inner.current = None;
    }
}

/// Counts `shards` as holding unpublished records at `ordinal`.
pub(crate) fn track(
    state: &mut EpochState,
    shards: impl IntoIterator<Item = ShardKey>,
    ordinal: u64,
) {
    for shard in shards {
        let runs = state.unpublished.entry(shard).or_default();
        // An ordinal not past the shard's last run is there already.
        if let Ok(more) = oss_format::with_ordinal(runs, ordinal) {
            *runs = more;
        }
    }
}
