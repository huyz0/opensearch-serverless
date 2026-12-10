//! A run of consecutive frames: `append` from the writer, `recover` from a
//! successor into a sealed epoch. One message shape for both.

use super::{
    INCARNATION_BYTES, LogFailure, MAX_RUN_BYTES, MAX_RUN_ENTRIES, read_incarnation, read_num,
    read_opt, read_writer, write_num, write_opt, write_writer,
};
use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// A run of frames from `first`, one ordinal each.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunRequest<'a> {
    /// The parent task.
    pub parent: TaskId,
    /// The writer node whose log this is.
    pub writer: String,
    /// The epoch.
    pub epoch: u64,
    /// The incarnation recorded for the replica.
    pub incarnation: [u8; INCARNATION_BYTES],
    /// The lowest ordinal the replica must hold contiguously.
    pub start: u64,
    /// The first frame's ordinal.
    pub first: u64,
    /// The writer's last add confirmed (ignored on recover).
    pub lac: Option<u64>,
    /// The writer's trim point; on a recover, the source replica's trim,
    /// at most `first`.
    pub trim: u64,
    /// The frames, borrowed from the message.
    pub frames: Vec<&'a [u8]>,
}

impl<'a> RunRequest<'a> {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a run past its bounds, a writer name
    /// past its bound or a number past `i64::MAX`.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        const WHAT: &str = "a quorum log run";
        check_run(self.first, &self.frames, WHAT)?;
        self.parent.write(out)?;
        write_writer(out, &self.writer)?;
        write_num(out, self.epoch)?;
        out.bytes(&self.incarnation)?;
        write_num(out, self.start)?;
        write_num(out, self.first)?;
        write_opt(out, self.lac)?;
        write_num(out, self.trim)?;
        out.count(self.frames.len())?;
        for frame in &self.frames {
            out.bytes_reference(frame)?;
        }
        Ok(())
    }

    /// Reads the request, borrowing its frames.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a run past [`MAX_RUN_ENTRIES`] or
    /// [`MAX_RUN_BYTES`], or a writer name past its bound;
    /// [`WireError::Malformed`] for an empty run, a negative number, a last
    /// ordinal past `i64::MAX` or bytes left over.
    pub fn read(input: &mut Input<'a>) -> Result<Self, WireError> {
        const WHAT: &str = "a quorum log run";
        let parent = TaskId::read(input)?;
        let writer = read_writer(input, WHAT)?;
        let epoch = read_num(input, WHAT)?;
        let incarnation = read_incarnation(input, WHAT)?;
        let start = read_num(input, WHAT)?;
        let first = read_num(input, WHAT)?;
        let lac = read_opt(input, WHAT)?;
        let trim = read_num(input, WHAT)?;
        let count = input.count(1, WHAT)?;
        if count > MAX_RUN_ENTRIES {
            return Err(WireError::too_large(WHAT, MAX_RUN_ENTRIES, count));
        }
        // ALLOC: at most MAX_RUN_ENTRIES borrowed slices, 16 B each.
        let mut frames = Vec::with_capacity(count);
        let mut bytes = 0usize;
        for _ in 0..count {
            let frame = input.bytes_reference(WHAT)?;
            bytes = bytes.saturating_add(frame.len());
            if bytes > MAX_RUN_BYTES {
                return Err(WireError::too_large(WHAT, MAX_RUN_BYTES, bytes));
            }
            frames.push(frame);
        }
        check_ordinals(first, frames.len(), WHAT)?;
        input.finish(WHAT)?;
        Ok(Self {
            parent,
            writer,
            epoch,
            incarnation,
            start,
            first,
            lac,
            trim,
            frames,
        })
    }
}

fn check_run(first: u64, frames: &[&[u8]], what: &'static str) -> Result<(), WireError> {
    if frames.len() > MAX_RUN_ENTRIES {
        return Err(WireError::too_large(what, MAX_RUN_ENTRIES, frames.len()));
    }
    let bytes: usize = frames.iter().map(|f| f.len()).sum();
    if bytes > MAX_RUN_BYTES {
        return Err(WireError::too_large(what, MAX_RUN_BYTES, bytes));
    }
    check_ordinals(first, frames.len(), what)
}

/// A run holds a frame and its last ordinal is at most `i64::MAX`.
fn check_ordinals(first: u64, count: usize, what: &'static str) -> Result<(), WireError> {
    if count == 0 {
        return Err(WireError::malformed(what, "a run holds a frame"));
    }
    let last = first.checked_add((count as u64).saturating_sub(1));
    if last.is_none_or(|l| l > i64::MAX as u64) {
        return Err(WireError::malformed(what, "a run ends at most at i64::MAX"));
    }
    Ok(())
}

/// What a run answers: why it stopped, if it did, then how far it was
/// accepted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunResponse {
    /// The last ordinal accepted, held and synced, if any.
    pub through: Option<u64>,
    /// Why the run stopped short, if it did.
    pub failure: Option<LogFailure>,
}

impl RunResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a number past `i64::MAX`.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match &self.failure {
            None => LogFailure::write_ok(out)?,
            Some(failure) => failure.write(out)?,
        }
        write_opt(out, self.through)
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] for an unknown status, a negative number or
    /// bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a quorum log run answer";
        let failure = LogFailure::read(input, WHAT)?;
        let through = read_opt(input, WHAT)?;
        input.finish(WHAT)?;
        Ok(Self { through, failure })
    }
}
