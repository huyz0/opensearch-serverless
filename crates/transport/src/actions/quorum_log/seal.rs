//! `incarnation` and `seal`: the replica's id, and fencing an epoch.

use super::{
    INCARNATION_BYTES, LogFailure, read_incarnation, read_num, read_opt, read_writer, write_num,
    write_opt, write_writer,
};
use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// Asks a replica its incarnation id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IncarnationRequest {
    /// The parent task.
    pub parent: TaskId,
}

impl IncarnationRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] for bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        let parent = TaskId::read(input)?;
        input.finish("a quorum log incarnation request")?;
        Ok(Self { parent })
    }
}

/// The replica's incarnation, or why it has none to give.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncarnationResponse(pub Result<[u8; INCARNATION_BYTES], LogFailure>);

impl IncarnationResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match &self.0 {
            Ok(id) => {
                LogFailure::write_ok(out)?;
                out.bytes(id)
            }
            Err(failure) => failure.write(out),
        }
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] for an unknown status or bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a quorum log incarnation answer";
        let answer = match LogFailure::read(input, WHAT)? {
            None => Ok(read_incarnation(input, WHAT)?),
            Some(failure) => Err(failure),
        };
        input.finish(WHAT)?;
        Ok(Self(answer))
    }
}

/// Seals an epoch of a writer's log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SealRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The writer node whose log this is.
    pub writer: String,
    /// The epoch to seal.
    pub epoch: u64,
}

impl SealRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a writer name past its bound or an epoch
    /// past `i64::MAX`.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        write_writer(out, &self.writer)?;
        write_num(out, self.epoch)
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the writer name and numbers; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a quorum log seal";
        let parent = TaskId::read(input)?;
        let writer = read_writer(input, WHAT)?;
        let epoch = read_num(input, WHAT)?;
        input.finish(WHAT)?;
        Ok(Self {
            parent,
            writer,
            epoch,
        })
    }
}

/// What a sealed replica holds of the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sealed {
    /// The last ordinal held contiguously (or below the trim point).
    pub last: Option<u64>,
    /// The highest last add confirmed the writer sent.
    pub lac: Option<u64>,
    /// The first ordinal of the run held, if the epoch is held at all.
    pub start: Option<u64>,
    /// The epoch's trim point at the replica.
    pub trim: u64,
    /// The replica's incarnation.
    pub incarnation: [u8; INCARNATION_BYTES],
}

/// A seal's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealResponse(pub Result<Sealed, LogFailure>);

impl SealResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a number past `i64::MAX`.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match &self.0 {
            Ok(s) => {
                LogFailure::write_ok(out)?;
                write_opt(out, s.last)?;
                write_opt(out, s.lac)?;
                write_opt(out, s.start)?;
                write_num(out, s.trim)?;
                out.bytes(&s.incarnation)
            }
            Err(failure) => failure.write(out),
        }
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] for an unknown status, a negative number or
    /// bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a quorum log seal answer";
        let answer = match LogFailure::read(input, WHAT)? {
            None => Ok(Sealed {
                last: read_opt(input, WHAT)?,
                lac: read_opt(input, WHAT)?,
                start: read_opt(input, WHAT)?,
                trim: read_num(input, WHAT)?,
                incarnation: read_incarnation(input, WHAT)?,
            }),
            Some(failure) => Err(failure),
        };
        input.finish(WHAT)?;
        Ok(Self(answer))
    }
}
