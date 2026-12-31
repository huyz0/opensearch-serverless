//! The seal a slot move asks of the node that holds a shard of an index in
//! a moving slot: every write the holder acknowledged is published and the
//! shard's head marked, so no node takes a write into it again until the
//! seal is lifted.
//!
//! The action exists only between Rust nodes; a Java node answers it with
//! an unknown-action refusal, and the seal then fails rather than pass a
//! shard unsealed.

use crate::actions::tail::ShardRef;
use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// `internal:serverless/slot_moves/seal`.
pub const SEAL_ACTION: &str = "internal:serverless/slot_moves/seal";

/// The ask: one shard, with the index's uuid, and whether to seal it or
/// lift its seal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SealRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The shard, with the index's uuid.
    pub shard: ShardRef,
    /// Seal (`true`) or lift the seal (`false`).
    pub sealed: bool,
}

impl SealRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.bool(self.sealed)
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a slot seal request";
        let parent = TaskId::read(input)?;
        let shard = ShardRef::read(input, WHAT)?;
        let sealed = input.bool(WHAT)?;
        Ok(Self {
            parent,
            shard,
            sealed,
        })
    }
}

/// The answer: the shard is as asked, or why it is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SealResponse {
    /// The shard's head says what was asked.
    Done,
    /// Why the node did not: it could not hold the shard, a publish failed,
    /// or the head moved.
    Refused {
        /// Why, as a message.
        reason: String,
        /// The live node whose head holds the shard, when that is why.
        holder: Option<String>,
    },
}

impl SealResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match self {
            Self::Done => out.bool(true),
            Self::Refused { reason, holder } => {
                out.bool(false)?;
                out.string(reason)?;
                out.optional_string(holder.as_deref())
            }
        }
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a slot seal answer";
        if input.bool(WHAT)? {
            Ok(Self::Done)
        } else {
            let reason = input.string(WHAT)?;
            let holder = input.optional_string(WHAT)?;
            Ok(Self::Refused { reason, holder })
        }
    }
}
