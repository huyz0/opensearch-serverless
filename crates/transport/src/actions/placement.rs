//! The placement messages: a writer about to hand a busy shard to the node
//! placement names asks that node to prepare it, restoring the commit it
//! will take over before the head changes hands.
//!
//! Once the head has moved, the old holder tells the new owner, so it opens
//! the shard before the writes the holder held back reach it.
//!
//! The actions exist only between Rust nodes; a Java node answers it with an
//! unknown-action refusal, and the writer then moves the shard as before.

use crate::actions::tail::ShardRef;
use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// The most reader ids a prepare carries.
pub const MAX_PREPARE_READERS: usize = 4096;

/// `internal:serverless/placement/prepare`.
pub const PREPARE_ACTION: &str = "internal:serverless/placement/prepare";

/// A holder's ask of the new owner to prepare a shard it is about to hand
/// over: the shard (with its incarnation), the asking node, the term it
/// holds the head at, the commit generation to restore, and the readers the
/// holder counts as having the shard open, so the new owner pushes its
/// commits to them too.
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
    /// The node ids whose readers have the shard open, at most
    /// [`MAX_PREPARE_READERS`]. Written only when there are some, so a
    /// prepare with none is the same bytes as before the field existed, and
    /// a node that does not know it reads the rest and ignores it.
    pub readers: Vec<String>,
}

impl PrepareRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit, and more than
    /// [`MAX_PREPARE_READERS`] readers.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.string(&self.from)?;
        out.vlong(self.term)?;
        out.vlong(self.generation)?;
        if self.readers.is_empty() {
            return Ok(());
        }
        if self.readers.len() > MAX_PREPARE_READERS {
            return Err(WireError::malformed(
                "a placement prepare request",
                "at most 4096 readers",
            ));
        }
        out.count(self.readers.len())?;
        for reader in &self.readers {
            out.string(reader)?;
        }
        Ok(())
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes, a term that is not positive, a negative
    /// generation, and more than [`MAX_PREPARE_READERS`] readers.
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
        // ALLOC: none until reserved below, at most MAX_PREPARE_READERS ids.
        let mut readers = Vec::new();
        if input.remaining() > 0 {
            let count = input.count(1, WHAT)?;
            if count > MAX_PREPARE_READERS {
                return Err(WireError::malformed(WHAT, "at most 4096 readers"));
            }
            // ALLOC: one id a reader, at most MAX_PREPARE_READERS.
            readers.reserve_exact(count);
            for _ in 0..count {
                readers.push(input.string(WHAT)?);
            }
        }
        Ok(Self {
            parent,
            shard,
            from,
            term,
            generation,
            readers,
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

/// `internal:serverless/placement/handed`.
pub const HANDED_ACTION: &str = "internal:serverless/placement/handed";

/// The old holder's word to the new owner, once its head swap landed: the
/// shard, the asking node, the head as written, and the commit register's
/// generation as the holder last wrote it, so the new owner opens the
/// shard from its standby with no head or register read before the
/// holder's held-back writes reach it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HandedRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The shard, with the index's uuid.
    pub shard: ShardRef,
    /// The node that held the shard.
    pub from: String,
    /// The head as the holder wrote it; not empty.
    pub head: Vec<u8>,
    /// The register generation the holder last wrote; -1 when it does not
    /// know it.
    pub generation: i64,
}

impl HandedRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.string(&self.from)?;
        out.bytes_reference(&self.head)?;
        out.zlong(self.generation)
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes, an empty head, and a generation below -1.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a placement handed request";
        let parent = TaskId::read(input)?;
        let shard = ShardRef::read(input, WHAT)?;
        let from = input.string(WHAT)?;
        // ALLOC: one head's bytes, at most what the message carried.
        let head = input.bytes_reference(WHAT)?.to_vec();
        if head.is_empty() {
            return Err(WireError::malformed(WHAT, "a head is not empty"));
        }
        let generation = input.zlong(WHAT)?;
        if generation < -1 {
            return Err(WireError::malformed(WHAT, "a generation is -1 or more"));
        }
        Ok(Self {
            parent,
            shard,
            from,
            head,
            generation,
        })
    }
}

/// The new owner's answer: whether it holds the shard now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HandedResponse {
    /// Whether the shard is open on the answering node.
    pub opened: bool,
}

impl HandedResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(self.opened)
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            opened: input.bool("a placement handed answer")?,
        })
    }
}
