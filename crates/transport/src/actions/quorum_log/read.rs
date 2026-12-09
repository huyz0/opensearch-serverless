//! `read`: entries of a sealed epoch, whole frames, bounded by bytes and
//! entries.

use super::{
    INCARNATION_BYTES, LogFailure, MAX_FRAME, MAX_READ_BYTES, MAX_READ_ENTRIES,
    READ_ENTRY_OVERHEAD, read_incarnation, read_num, read_writer, write_num, write_writer,
};
use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

const DONE: u8 = 0;
const LACKS: u8 = 1;
const MORE: u8 = 2;

/// Reads `[from, to]` of a sealed epoch.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogReadRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The writer node whose log this is.
    pub writer: String,
    /// The sealed epoch.
    pub epoch: u64,
    /// The incarnation the fragment records for the replica, if known: a
    /// replica of another incarnation refuses.
    pub incarnation: Option<[u8; INCARNATION_BYTES]>,
    /// The first ordinal wanted.
    pub from: u64,
    /// The epoch's closed last entry.
    pub to: u64,
    /// Bytes past which the answer stops, after its first entry, each
    /// entry counted with [`READ_ENTRY_OVERHEAD`]; at most
    /// [`MAX_READ_BYTES`].
    pub max_bytes: u32,
    /// Answer each entry's prefix and header only, `max_bytes` counting
    /// the bytes answered. Written only when set: a replica built before
    /// this field serves whole-entry reads as before and refuses a headers
    /// read (bytes left over).
    pub headers: bool,
}

impl LogReadRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a writer name, a number or `max_bytes`
    /// past its bound.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        if self.max_bytes as usize > MAX_READ_BYTES {
            return Err(WireError::too_large(
                "a quorum log read",
                MAX_READ_BYTES,
                self.max_bytes as usize,
            ));
        }
        self.parent.write(out)?;
        write_writer(out, &self.writer)?;
        write_num(out, self.epoch)?;
        out.bool(self.incarnation.is_some())?;
        if let Some(id) = &self.incarnation {
            out.bytes(id)?;
        }
        write_num(out, self.from)?;
        write_num(out, self.to)?;
        out.vlong(i64::from(self.max_bytes))?;
        if self.headers {
            out.bool(true)?;
        }
        Ok(())
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for `max_bytes` past [`MAX_READ_BYTES`];
    /// as the writer name and numbers; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a quorum log read";
        let parent = TaskId::read(input)?;
        let writer = read_writer(input, WHAT)?;
        let epoch = read_num(input, WHAT)?;
        let incarnation = if input.bool(WHAT)? {
            Some(read_incarnation(input, WHAT)?)
        } else {
            None
        };
        let from = read_num(input, WHAT)?;
        let to = read_num(input, WHAT)?;
        let max_bytes = read_num(input, WHAT)?;
        if max_bytes > MAX_READ_BYTES as u64 {
            return Err(WireError::too_large(
                WHAT,
                MAX_READ_BYTES,
                usize::try_from(max_bytes).unwrap_or(usize::MAX),
            ));
        }
        let headers = input.remaining() > 0 && input.bool(WHAT)?;
        input.finish(WHAT)?;
        Ok(Self {
            parent,
            writer,
            epoch,
            incarnation,
            from,
            to,
            max_bytes: max_bytes as u32,
            headers,
        })
    }
}

/// Why a read stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogReadEnd {
    /// Every entry up to `to` was answered.
    Done,
    /// The replica holds no entry at this ordinal.
    Lacks(u64),
    /// A bound was reached; read on from this ordinal.
    More(u64),
}

/// The entries read, borrowed from the message, and the replica's
/// incarnation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogReadResponse<'a>(pub Result<LogRead<'a>, LogFailure>);

/// A read that succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRead<'a> {
    /// The replica's incarnation.
    pub incarnation: [u8; INCARNATION_BYTES],
    /// Each entry's ordinal and frame, in order.
    pub entries: Vec<(u64, &'a [u8])>,
    /// Why the read stopped.
    pub end: LogReadEnd,
}

/// The most bytes a read answer takes on the wire: its entries, each
/// counted with its overhead, fill at most [`MAX_READ_BYTES`], or its first
/// entry alone is at most a whole frame; then the status, incarnation,
/// count and end.
pub const MAX_READ_ANSWER_BYTES: usize = if MAX_READ_BYTES > MAX_FRAME {
    MAX_READ_BYTES
} else {
    MAX_FRAME + READ_ENTRY_OVERHEAD
} + 64;

// The largest answer fits a default transport frame.
const _: () = assert!(MAX_READ_ANSWER_BYTES < crate::server::DEFAULT_MAX_FRAME_BYTES);

impl<'a> LogReadResponse<'a> {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for more than [`MAX_READ_ENTRIES`] entries,
    /// a frame past [`MAX_FRAME`] or a number past `i64::MAX`.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        const WHAT: &str = "a quorum log read answer";
        let read = match &self.0 {
            Ok(read) => read,
            Err(failure) => return failure.write(out),
        };
        if read.entries.len() > MAX_READ_ENTRIES {
            return Err(WireError::too_large(
                WHAT,
                MAX_READ_ENTRIES,
                read.entries.len(),
            ));
        }
        LogFailure::write_ok(out)?;
        out.bytes(&read.incarnation)?;
        out.count(read.entries.len())?;
        for &(ordinal, frame) in &read.entries {
            if frame.len() > MAX_FRAME {
                return Err(WireError::too_large(WHAT, MAX_FRAME, frame.len()));
            }
            write_num(out, ordinal)?;
            out.bytes_reference(frame)?;
        }
        match read.end {
            LogReadEnd::Done => out.byte(DONE),
            LogReadEnd::Lacks(o) => {
                out.byte(LACKS)?;
                write_num(out, o)
            }
            LogReadEnd::More(o) => {
                out.byte(MORE)?;
                write_num(out, o)
            }
        }
    }

    /// Reads the answer, borrowing its frames.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past [`MAX_READ_ENTRIES`] or [`MAX_FRAME`];
    /// [`WireError::Malformed`] for an unknown status or end, a negative
    /// number or bytes left over.
    pub fn read(input: &mut Input<'a>) -> Result<Self, WireError> {
        const WHAT: &str = "a quorum log read answer";
        if let Some(failure) = LogFailure::read(input, WHAT)? {
            input.finish(WHAT)?;
            return Ok(Self(Err(failure)));
        }
        let incarnation = read_incarnation(input, WHAT)?;
        let count = input.count(2, WHAT)?;
        if count > MAX_READ_ENTRIES {
            return Err(WireError::too_large(WHAT, MAX_READ_ENTRIES, count));
        }
        // ALLOC: at most MAX_READ_ENTRIES entries, 24 B each.
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let ordinal = read_num(input, WHAT)?;
            let frame = input.bytes_reference(WHAT)?;
            if frame.len() > MAX_FRAME {
                return Err(WireError::too_large(WHAT, MAX_FRAME, frame.len()));
            }
            entries.push((ordinal, frame));
        }
        let end = match input.byte(WHAT)? {
            DONE => LogReadEnd::Done,
            LACKS => LogReadEnd::Lacks(read_num(input, WHAT)?),
            MORE => LogReadEnd::More(read_num(input, WHAT)?),
            _ => return Err(WireError::malformed(WHAT, "an unknown read end")),
        };
        input.finish(WHAT)?;
        Ok(Self(Ok(LogRead {
            incarnation,
            entries,
            end,
        })))
    }
}
