//! The failures a follower answers with, written as the Java's
//! `StreamOutput.writeException` writes them without stack traces, so a
//! Java cluster manager reads the same exception type it would get from a
//! Java node.

use oss_transport::WireError;
use oss_transport::stream::{Input, Output};

/// Which exception a [`Rejection`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionKind {
    /// `CoordinationStateRejectedException`: a stale term or version, a
    /// foreign cluster, a check from a manager this node does not follow.
    CoordinationState,
    /// `IncompatibleClusterStateVersionException`: a diff this node cannot
    /// apply; the manager sends the full state instead.
    IncompatibleVersion,
    /// `IllegalArgumentException`: a state the applier refuses, such as one
    /// holding a custom it cannot read.
    IllegalArgument,
    /// `IllegalStateException`: a request this node cannot serve now.
    IllegalState,
}

/// `OpenSearchServerException` registry ids, and the stream's keys for the
/// JDK exceptions.
const COORDINATION_STATE_ID: i32 = 150;
const INCOMPATIBLE_VERSION_ID: i32 = 75;
const ILLEGAL_ARGUMENT_KEY: i32 = 6;
const ILLEGAL_STATE_KEY: i32 = 14;

/// A refused request: the exception type and its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// The type.
    pub kind: RejectionKind,
    /// The message, as the Java words it.
    pub message: String,
}

impl Rejection {
    /// A `CoordinationStateRejectedException`.
    pub fn coordination(message: String) -> Self {
        Self {
            kind: RejectionKind::CoordinationState,
            message,
        }
    }

    /// An `IncompatibleClusterStateVersionException`.
    pub fn incompatible(message: String) -> Self {
        Self {
            kind: RejectionKind::IncompatibleVersion,
            message,
        }
    }

    /// `writeException(e)` for this exception, no cause and no stack trace.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(true)?;
        match self.kind {
            RejectionKind::CoordinationState | RejectionKind::IncompatibleVersion => {
                out.vint(0)?;
                out.vint(match self.kind {
                    RejectionKind::CoordinationState => COORDINATION_STATE_ID,
                    _ => INCOMPATIBLE_VERSION_ID,
                })?;
                out.optional_string(Some(&self.message))?;
                // No cause; no stack frames, suppressed, headers or metadata.
                out.bool(false)?;
                for _ in 0..4 {
                    out.count(0)?;
                }
                Ok(())
            }
            RejectionKind::IllegalArgument | RejectionKind::IllegalState => {
                out.vint(match self.kind {
                    RejectionKind::IllegalArgument => ILLEGAL_ARGUMENT_KEY,
                    _ => ILLEGAL_STATE_KEY,
                })?;
                out.optional_string(Some(&self.message))?;
                // No cause; no stack frames or suppressed.
                out.bool(false)?;
                out.count(0)?;
                out.count(0)
            }
        }
    }

    /// Reads an exception this type writes.
    ///
    /// # Errors
    ///
    /// As the stream reads; [`WireError::Malformed`] for none, an exception
    /// of another type, or one with a cause, stack frames or extras.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a coordination rejection";
        const OTHER: &str = "an exception this follower does not write";
        if !input.bool(WHAT)? {
            return Err(WireError::Malformed {
                what: WHAT,
                reason: "no exception",
            });
        }
        let (kind, counts) = match input.vint(WHAT)? {
            0 => match input.vint(WHAT)? {
                COORDINATION_STATE_ID => (RejectionKind::CoordinationState, 4),
                INCOMPATIBLE_VERSION_ID => (RejectionKind::IncompatibleVersion, 4),
                _ => return Err(malformed(OTHER)),
            },
            ILLEGAL_ARGUMENT_KEY => (RejectionKind::IllegalArgument, 2),
            ILLEGAL_STATE_KEY => (RejectionKind::IllegalState, 2),
            _ => return Err(malformed(OTHER)),
        };
        let message = input.optional_string(WHAT)?.unwrap_or_default();
        if input.bool(WHAT)? {
            return Err(malformed("an exception with a cause"));
        }
        for _ in 0..counts {
            if input.count(0, WHAT)? != 0 {
                return Err(malformed("an exception with stack frames or extras"));
            }
        }
        Ok(Self { kind, message })
    }
}

fn malformed(reason: &'static str) -> WireError {
    WireError::Malformed {
        what: "a coordination rejection",
        reason,
    }
}
