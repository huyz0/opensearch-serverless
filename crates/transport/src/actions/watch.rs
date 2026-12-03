//! The owner of a managed index tells a shard's writer the per-shard
//! document count at which to report: `WatchRequest` and its answer.
//!
//! A writer reads index settings only when it opens a shard, so the watch
//! travels as a message and lives in the writer's memory alone. The owner
//! sends it on entering a state that waits on a count and repeats it while
//! the index waits; the writer answers the report with a
//! [`threshold`](super::threshold) request.
//!
//! The action exists only between Rust nodes; a Java node answers it with an
//! unknown-action refusal.

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/ism/watch`.
pub const WATCH_ACTION: &str = "internal:serverless/ism/watch";

/// The owner naming a shard and the count at which its writer reports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WatchRequest {
    /// The managed index's name.
    pub index: String,
    /// Its uuid, so a deleted and recreated name is not confused.
    pub uuid: String,
    /// The shard.
    pub shard: i32,
    /// The shard's live document count at which to report.
    pub threshold: u64,
}

impl WatchRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit, and a threshold past
    /// a signed long.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        let threshold = i64::try_from(self.threshold)
            .map_err(|_| WireError::malformed("a watch", "a count within a signed long"))?;
        out.string(&self.index)?;
        out.string(&self.uuid)?;
        out.vint(self.shard)?;
        out.vlong(threshold)
    }

    /// Reads a request.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and a negative shard or threshold.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a watch";
        let index = input.string(WHAT)?;
        let uuid = input.string(WHAT)?;
        let shard = input.vint(WHAT)?;
        let threshold = input.vlong(WHAT)?;
        if shard < 0 {
            return Err(WireError::malformed(WHAT, "a shard of zero or more"));
        }
        let threshold = u64::try_from(threshold)
            .map_err(|_| WireError::malformed(WHAT, "a count of zero or more"))?;
        Ok(Self {
            index,
            uuid,
            shard,
            threshold,
        })
    }
}

/// The writer's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WatchResponse {
    /// The node holds the shard and keeps the watch; false when it does not,
    /// and the owner tries the shard's holder next time.
    pub held: bool,
}

impl WatchResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(self.held)
    }

    /// Reads an answer.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            held: input.bool("a watch answer")?,
        })
    }
}
