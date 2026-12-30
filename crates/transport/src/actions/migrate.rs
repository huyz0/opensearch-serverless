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

/// `internal:serverless/migrate/ids`: a page of a target shard's live
/// documents in `_id` order, which a resumed migration sweeps for the ones
/// its source no longer holds.
pub const IDS_ACTION: &str = "internal:serverless/migrate/ids";

/// The ask: one shard, the id the page starts after, and how many at most.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IdsRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The shard, with the index's uuid.
    pub shard: ShardRef,
    /// The last id of the page before; none for the first page.
    pub after: Option<String>,
    /// The most documents of the page.
    pub max: u32,
}

impl IdsRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        self.shard.write(out)?;
        out.optional_string(self.after.as_deref())?;
        out.vlong(i64::from(self.max))
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and a page size past `u32`.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a migration ids request";
        let parent = TaskId::read(input)?;
        let shard = ShardRef::read(input, WHAT)?;
        let after = input.optional_string(WHAT)?;
        let max = u32::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a page size within u32"))?;
        Ok(Self {
            parent,
            shard,
            after,
            max,
        })
    }
}

/// One live document of a page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageDoc {
    /// Its `_id`.
    pub id: String,
    /// Its custom routing, if any.
    pub routing: Option<String>,
    /// Its `_version`.
    pub version: i64,
}

/// The answer: a page, empty past the last id, or why there is none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdsResponse {
    /// The page, in `_id` order.
    Page(Vec<PageDoc>),
    /// Why the node did not read one: it does not hold the shard, or the
    /// refresh or a read failed.
    Refused(String),
}

impl IdsResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match self {
            Self::Page(docs) => {
                out.bool(true)?;
                out.count(docs.len())?;
                for doc in docs {
                    out.string(&doc.id)?;
                    out.optional_string(doc.routing.as_deref())?;
                    out.zlong(doc.version)?;
                }
                Ok(())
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
    /// As the reads it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a migration ids answer";
        if !input.bool(WHAT)? {
            return Ok(Self::Refused(input.string(WHAT)?));
        }
        // Each document is at least an empty id, an absent routing and a
        // one-byte version.
        let n = input.count(3, WHAT)?;
        // ALLOC: one entry a document, bounded by the bytes the answer holds.
        let mut docs = Vec::with_capacity(n);
        for _ in 0..n {
            docs.push(PageDoc {
                id: input.string(WHAT)?,
                routing: input.optional_string(WHAT)?,
                version: input.zlong(WHAT)?,
            });
        }
        Ok(Self::Page(docs))
    }
}

/// `internal:serverless/migrate/nudge`: tells the node a migration's record
/// names that its record changed (a cancel or a signal written from another
/// node), so the run reads it now rather than at its next checkpoint.
pub const NUDGE_ACTION: &str = "internal:serverless/migrate/nudge";

/// `internal:serverless/migrate/adopt`: asks the node that writes a
/// migration's source to resume a run whose node is gone. The ask and the
/// answer are a nudge's: the id, and whether the run now runs there.
pub const ADOPT_ACTION: &str = "internal:serverless/migrate/adopt";

/// `internal:serverless/replication/nudge`: tells the node serving a
/// follow's registry bucket that the follow started or stopped, so it holds
/// or drops it now rather than at its next registry read. The ask and the
/// answer are a nudge's: the follower's name, and whether the node serves
/// its bucket.
pub const FOLLOW_NUDGE_ACTION: &str = "internal:serverless/replication/nudge";

/// The ask: the migration's id.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NudgeRequest {
    /// The parent task.
    pub parent: TaskId,
    /// The migration's id.
    pub id: String,
}

impl NudgeRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.parent.write(out)?;
        out.string(&self.id)
    }

    /// Reads the request.
    ///
    /// # Errors
    ///
    /// As the reads it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a migration nudge";
        let parent = TaskId::read(input)?;
        let id = input.string(WHAT)?;
        Ok(Self { parent, id })
    }
}

/// The answer: whether the migration runs on the node told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NudgeResponse {
    /// The run is here and will read its record.
    pub running: bool,
}

impl NudgeResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(self.running)
    }

    /// Reads the answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        Ok(Self {
            running: input.bool("a migration nudge answer")?,
        })
    }
}
