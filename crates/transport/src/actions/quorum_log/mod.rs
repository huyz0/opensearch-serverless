//! The quorum write log's replica actions (`internal:serverless/log/*`):
//! a writer appends runs of frames to peers, a successor seals, recovers
//! and reads a sealed epoch.
//!
//! Only Rust nodes speak them; a Java or older node answers with an
//! unknown-action refusal, which callers treat as [`LogFailure::Off`].
//! Every answer starts with a status byte: success, or one code per
//! replica refusal, [`LogFailure::Off`] or [`LogFailure::Starting`].
//! Epochs, ordinals and trim points are at most `i64::MAX` on the wire.

mod failure;
mod read;
mod run;
mod seal;
#[cfg(test)]
mod tests;

pub use failure::LogFailure;
pub use read::{LogRead, LogReadEnd, LogReadRequest, LogReadResponse, MAX_READ_ANSWER_BYTES};
pub use run::{RunRequest, RunResponse};
pub use seal::{IncarnationRequest, IncarnationResponse, SealRequest, SealResponse, Sealed};

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/log/incarnation`: the replica's incarnation id.
pub const INCARNATION_ACTION: &str = "internal:serverless/log/incarnation";
/// `internal:serverless/log/append`: a run of the writer's frames.
pub const APPEND_ACTION: &str = "internal:serverless/log/append";
/// `internal:serverless/log/seal`: fences an epoch.
pub const SEAL_ACTION: &str = "internal:serverless/log/seal";
/// `internal:serverless/log/recover`: a run of recovered frames into a
/// sealed epoch.
pub const RECOVER_ACTION: &str = "internal:serverless/log/recover";
/// `internal:serverless/log/read`: entries of a sealed epoch.
pub const READ_ACTION: &str = "internal:serverless/log/read";

/// Every quorum log action, for a lane.
pub const ACTIONS: [&str; 5] = [
    INCARNATION_ACTION,
    APPEND_ACTION,
    SEAL_ACTION,
    RECOVER_ACTION,
    READ_ACTION,
];

/// The longest writer name, in bytes.
pub const MAX_WRITER_NAME: usize = 255;
/// The most frames in one run.
pub const MAX_RUN_ENTRIES: usize = 256;
/// The most frame bytes in one run.
pub const MAX_RUN_BYTES: usize = 16 << 20;
/// The most bytes a read asks for, past its first entry.
pub const MAX_READ_BYTES: usize = 16 << 20;
/// The most entries one read answers.
pub const MAX_READ_ENTRIES: usize = 4096;
/// The largest frame, the first entry of a read included.
pub const MAX_FRAME: usize = 16 << 20;
/// Bytes a read answer spends on an entry beside its frame, at most.
pub const READ_ENTRY_OVERHEAD: usize = 16;
/// Bytes an incarnation id holds.
pub const INCARNATION_BYTES: usize = 16;

/// Writes a number at most `i64::MAX`.
fn write_num(out: &mut Output<'_>, n: u64) -> Result<(), WireError> {
    let n = i64::try_from(n)
        .map_err(|_| WireError::too_large("a quorum log number", i64::MAX as usize, usize::MAX))?;
    out.vlong(n)
}

fn read_num(input: &mut Input<'_>, what: &'static str) -> Result<u64, WireError> {
    u64::try_from(input.vlong(what)?)
        .map_err(|_| WireError::malformed(what, "a number is not negative"))
}

fn write_opt(out: &mut Output<'_>, n: Option<u64>) -> Result<(), WireError> {
    out.bool(n.is_some())?;
    n.map_or(Ok(()), |n| write_num(out, n))
}

fn read_opt(input: &mut Input<'_>, what: &'static str) -> Result<Option<u64>, WireError> {
    if input.bool(what)? {
        read_num(input, what).map(Some)
    } else {
        Ok(None)
    }
}

fn write_writer(out: &mut Output<'_>, writer: &str) -> Result<(), WireError> {
    if writer.is_empty() {
        return Err(WireError::malformed(
            "a quorum log writer",
            "a writer is named",
        ));
    }
    if writer.len() > MAX_WRITER_NAME {
        return Err(WireError::too_large(
            "a quorum log writer",
            MAX_WRITER_NAME,
            writer.len(),
        ));
    }
    out.string(writer)
}

fn read_writer(input: &mut Input<'_>, what: &'static str) -> Result<String, WireError> {
    let writer = input.string(what)?;
    if writer.len() > MAX_WRITER_NAME {
        return Err(WireError::too_large(what, MAX_WRITER_NAME, writer.len()));
    }
    if writer.is_empty() {
        return Err(WireError::malformed(what, "a writer is named"));
    }
    Ok(writer)
}

fn read_incarnation(
    input: &mut Input<'_>,
    what: &'static str,
) -> Result<[u8; INCARNATION_BYTES], WireError> {
    let bytes = input.take(INCARNATION_BYTES, what)?;
    let mut id = [0; INCARNATION_BYTES];
    id.copy_from_slice(bytes);
    Ok(id)
}
