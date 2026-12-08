//! The status byte every answer starts with, and what a failure carries.

use super::{read_num, read_opt, write_num, write_opt};
use crate::error::WireError;
use crate::stream::{Input, Output};

const OK: u8 = 0;
const FENCED: u8 = 1;
const WRONG_INCARNATION: u8 = 2;
const GAP: u8 = 3;
const MISMATCH: u8 = 4;
const NOT_SEALED: u8 = 5;
const TRIMMED: u8 = 6;
const BELOW_START: u8 = 7;
const TOO_LARGE: u8 = 8;
const FULL: u8 = 9;
const INVALID: u8 = 10;
const CORRUPT: u8 = 11;
const BROKEN: u8 = 12;
const OFF: u8 = 13;
const STARTING: u8 = 14;

/// Why a replica did not do what was asked: its refusal, or why it runs
/// no replica now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogFailure {
    /// The epoch is below the writer's highest or at or below its floor.
    Fenced {
        /// The writer's seal floor.
        floor: Option<u64>,
        /// The highest epoch the writer appended at.
        highest: Option<u64>,
    },
    /// The request named another incarnation of the replica.
    WrongIncarnation,
    /// The ordinal does not follow the replica's run.
    Gap {
        /// The last ordinal held contiguously.
        last: Option<u64>,
    },
    /// The ordinal is held with other bytes.
    Mismatch,
    /// The epoch is not sealed at the replica.
    NotSealed,
    /// Below the epoch's trim point.
    Trimmed {
        /// The trim point.
        trim: u64,
    },
    /// Below the run the replica holds.
    BelowStart {
        /// The run's first ordinal.
        start: u64,
    },
    /// A frame past the replica's bound.
    TooLarge,
    /// A per-node bound is reached.
    Full,
    /// The request breaks the protocol.
    Invalid,
    /// A held entry failed its checksum.
    Corrupt,
    /// The journal failed a write or fsync; nothing is answered until the
    /// node restarts.
    Broken,
    /// The node runs no replica.
    Off,
    /// The replica is still opening: busy, ask again later.
    Starting,
}

impl LogFailure {
    /// Writes the status byte and fields of an answer that failed.
    pub(super) fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match *self {
            Self::Fenced { floor, highest } => {
                out.byte(FENCED)?;
                write_opt(out, floor)?;
                write_opt(out, highest)
            }
            Self::WrongIncarnation => out.byte(WRONG_INCARNATION),
            Self::Gap { last } => {
                out.byte(GAP)?;
                write_opt(out, last)
            }
            Self::Mismatch => out.byte(MISMATCH),
            Self::NotSealed => out.byte(NOT_SEALED),
            Self::Trimmed { trim } => {
                out.byte(TRIMMED)?;
                write_num(out, trim)
            }
            Self::BelowStart { start } => {
                out.byte(BELOW_START)?;
                write_num(out, start)
            }
            Self::TooLarge => out.byte(TOO_LARGE),
            Self::Full => out.byte(FULL),
            Self::Invalid => out.byte(INVALID),
            Self::Corrupt => out.byte(CORRUPT),
            Self::Broken => out.byte(BROKEN),
            Self::Off => out.byte(OFF),
            Self::Starting => out.byte(STARTING),
        }
    }

    /// Writes the status byte of an answer that succeeded.
    pub(super) fn write_ok(out: &mut Output<'_>) -> Result<(), WireError> {
        out.byte(OK)
    }

    /// Reads a status byte: `None` for success, else the failure.
    pub(super) fn read(
        input: &mut Input<'_>,
        what: &'static str,
    ) -> Result<Option<Self>, WireError> {
        Ok(Some(match input.byte(what)? {
            OK => return Ok(None),
            FENCED => Self::Fenced {
                floor: read_opt(input, what)?,
                highest: read_opt(input, what)?,
            },
            WRONG_INCARNATION => Self::WrongIncarnation,
            GAP => Self::Gap {
                last: read_opt(input, what)?,
            },
            MISMATCH => Self::Mismatch,
            NOT_SEALED => Self::NotSealed,
            TRIMMED => Self::Trimmed {
                trim: read_num(input, what)?,
            },
            BELOW_START => Self::BelowStart {
                start: read_num(input, what)?,
            },
            TOO_LARGE => Self::TooLarge,
            FULL => Self::Full,
            INVALID => Self::Invalid,
            CORRUPT => Self::Corrupt,
            BROKEN => Self::Broken,
            OFF => Self::Off,
            STARTING => Self::Starting,
            _ => return Err(WireError::malformed(what, "an unknown status")),
        }))
    }
}
