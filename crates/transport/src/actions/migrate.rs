//! The count a migration asks of the node that holds a target shard, while
//! it holds every source shard: the shard's live root documents after a
//! refresh that publishes nothing.
//!
//! The count is cardinality only: it finds a lost or an extra document, not
//! a changed one.
//!
//! The action exists only between Rust nodes; a Java node answers it with an
//! unknown-action refusal, and the migration then fails rather than cut over
//! unchecked.

use crate::actions::tail::ShardRef;
use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// `internal:serverless/migrate/count`.
pub const COUNT_ACTION: &str = "internal:serverless/migrate/count";

/// The ask: one shard, with the index's uuid, and whether the holder may
/// open it to count it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CountRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The shard, with the index's uuid.
    pub shard: ShardRef,
    /// Whether a shard that is not open may be opened to be counted;
    /// without it, one that is not open is refused, so a count made while
    /// a migration holds its source reads nothing from the store.
    pub open: bool,
}

impl CountRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.bool(self.open)
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a migration count request";
        let parent = TaskId::read(input)?;
        let shard = ShardRef::read(input, WHAT)?;
        let open = input.bool(WHAT)?;
        Ok(Self {
            parent,
            shard,
            open,
        })
    }
}

/// The answer: the shard's live root documents, or why there is no count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CountResponse {
    /// The live root documents the shard holds.
    Counted(u64),
    /// Why the node did not count: it does not hold the shard, or the
    /// refresh failed.
    Refused(String),
}

impl CountResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit, and a count past
    /// the wire's range.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match self {
            Self::Counted(n) => {
                let n = i64::try_from(*n).map_err(|_| {
                    WireError::malformed("a migration count answer", "a count within i64")
                })?;
                out.bool(true)?;
                out.vlong(n)
            }
            Self::Refused(why) => {
                out.bool(false)?;
                out.string(why)
            }
        }
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and a negative count.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a migration count answer";
        if input.bool(WHAT)? {
            let n = input.vlong(WHAT)?;
            let n = u64::try_from(n)
                .map_err(|_| WireError::malformed(WHAT, "a count is not negative"))?;
            Ok(Self::Counted(n))
        } else {
            Ok(Self::Refused(input.string(WHAT)?))
        }
    }
}
