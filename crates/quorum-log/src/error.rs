//! Why a request is refused, and why a journal will not open.

use std::fmt;
use std::io;

/// Why the replica refused a request. A refusal changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The epoch is below the writer's highest epoch seen, or at or below
    /// its seal floor, or one the writer's register dropped (forgotten:
    /// then `floor` and `highest` need not explain it).
    Fenced {
        /// The writer's seal floor.
        floor: Option<u64>,
        /// The highest epoch the writer has appended at.
        highest: Option<u64>,
    },
    /// The request named another incarnation of this replica: a wiped or
    /// rebuilt replica is never counted for an older fragment.
    WrongIncarnation,
    /// The ordinal does not follow the replica's contiguous run; the
    /// sender resends from `last + 1` (or from the epoch's start).
    Gap {
        /// The last ordinal held contiguously, if any.
        last: Option<u64>,
    },
    /// The ordinal is held with other bytes.
    Mismatch,
    /// `recover` or `read` on an epoch not sealed at this replica.
    NotSealed,
    /// `recover` or `read` below the epoch's trim point.
    Trimmed {
        /// The epoch's trim point.
        trim: u64,
    },
    /// The ordinal is at or past the trim point but below the run this
    /// replica holds: it does not hold it and never will.
    BelowStart {
        /// The lowest ordinal of this replica's run.
        start: u64,
    },
    /// The frame is larger than [`crate::MAX_FRAME`]: never accepted.
    TooLarge,
    /// A per-node bound is reached (writers, epochs, entries, journal
    /// bytes); a later request may pass.
    Full,
    /// The request breaks the protocol: an empty or overlong writer name,
    /// a `lac` not below the ordinal, or a trim past `lac + 1`.
    Invalid,
    /// A held entry failed its checksum when read back.
    Corrupt,
    /// The journal failed a write or an fsync: nothing more is answered
    /// until it is opened again.
    Broken,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "quorum log replica refused: {self:?}")
    }
}

impl std::error::Error for Refusal {}

/// Why a journal will not open. Every case but `Io` and `Locked` means
/// this replica cannot prove what it held, so it must not answer under its
/// old incarnation.
#[derive(Debug)]
pub enum OpenError {
    /// The disk failed.
    Io(io::Error),
    /// Another process holds the journal open.
    Locked,
    /// Segments exist without the incarnation file, or the file without
    /// segments, or a segment header names another incarnation.
    Incarnation,
    /// A frame that does not check is followed by one that does, a
    /// segment lacks its header, or the entries replayed leave a hole.
    Corrupt(String),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "quorum log journal: {e}"),
            Self::Locked => f.write_str("quorum log journal is open in another process"),
            Self::Incarnation => f.write_str("quorum log journal's incarnation cannot be proved"),
            Self::Corrupt(why) => write!(f, "quorum log journal is corrupt: {why}"),
        }
    }
}

impl std::error::Error for OpenError {}

impl From<io::Error> for OpenError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
