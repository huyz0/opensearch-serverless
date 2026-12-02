//! The placement messages: a writer about to hand a busy shard to the node
//! placement names asks that node to prepare it, restoring the commit it
//! will take over before the head changes hands.
//!
//! The action exists only between Rust nodes; a Java node answers it with an
//! unknown-action refusal, and the writer then moves the shard as before.

use crate::actions::tail::ShardRef;
use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// `internal:serverless/placement/prepare`.
pub const PREPARE_ACTION: &str = "internal:serverless/placement/prepare";

/// A holder's ask of the new owner to prepare a shard it is about to hand
/// over: the shard (with its incarnation), the asking node, the term it
/// holds the head at, and the commit generation to restore.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrepareRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The shard, with the index's uuid.
    pub shard: ShardRef,
    /// The node holding the shard now.
    pub from: String,
    /// The term the holder holds the head at; positive.
    pub term: i64,
    /// The generation of the commit register to restore; not negative.
    pub generation: i64,
}

impl PrepareRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.string(&self.from)?;
        out.vlong(self.term)?;
        out.vlong(self.generation)
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and a term that is not positive or a negative
    /// generation.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a placement prepare request";
        let parent = TaskId::read(input)?;
        let shard = ShardRef::read(input, WHAT)?;
        let from = input.string(WHAT)?;
        let term = input.vlong(WHAT)?;
        if term < 1 {
            return Err(WireError::malformed(WHAT, "a term is positive"));
        }
        let generation = input.vlong(WHAT)?;
        if generation < 0 {
            return Err(WireError::malformed(WHAT, "a generation is not negative"));
        }
        Ok(Self {
            parent,
            shard,
            from,
            term,
            generation,
        })
    }
}

/// The new owner's answer: its process's ephemeral id when it prepared the
/// shard, or why it would not.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrepareResponse {
    /// The answering process's ephemeral id, when it prepared the shard.
    pub ephemeral_id: Option<String>,
    /// Why it did not, when it did not.
    pub refused: Option<String>,
}

impl PrepareResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.optional_string(self.ephemeral_id.as_deref())?;
        out.optional_string(self.refused.as_deref())
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and an answer that carries both an id and a
    /// refusal, neither, or an empty id.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a placement prepare answer";
        let ephemeral_id = input.optional_string(WHAT)?;
        let refused = input.optional_string(WHAT)?;
        match (&ephemeral_id, &refused) {
            (Some(id), None) if !id.is_empty() => {}
            (None, Some(_)) => {}
            _ => {
                return Err(WireError::malformed(
                    WHAT,
                    "an answer carries a non-empty id or a refusal, not both",
                ));
            }
        }
        Ok(Self {
            ephemeral_id,
            refused,
        })
    }
}
