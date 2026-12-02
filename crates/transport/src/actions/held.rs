//! A reader names to a shard's writer the shards it has open: `HeldRequest`
//! and its answer.
//!
//! A writer pushes each commit to the readers placement ranks first and to
//! the readers that answered a push that they have the shard open, which it
//! knows only in memory. After a crash, a restart or a move, the shard's new
//! writer knows none of them, so a reader that is not ranked first tells it.
//! The answer carries, for each shard the writer holds, the commit it last
//! published, so a reader that missed the takeover's first commit on a shard
//! that has gone quiet still gets it.
//!
//! The action exists only between Rust nodes; a Java node answers it with an
//! unknown-action refusal, and the reader keeps what it has.

use crate::actions::tail::ShardRef;
use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/commit/held`.
pub const HELD_ACTION: &str = "internal:serverless/commit/held";

/// The most shards one request names.
pub const MAX_HELD_SHARDS: usize = 4096;

/// The fewest bytes a named shard takes on the wire: two empty strings and
/// a one-byte shard number.
const MIN_SHARD_BYTES: usize = 3;

/// A reader naming the shards it has open, of those the receiver writes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeldRequest {
    /// The reader's node id.
    pub from: String,
    /// The shards, each with its index's uuid.
    pub shards: Vec<ShardRef>,
    /// Whether the answer carries commits: a reader that only reminds the
    /// writer of what it already told asks for none.
    pub commits: bool,
    /// Other readers that have the shards open, named by a writer that
    /// learned the receiver holds them: at most [`MAX_HELD_SHARDS`]. Written
    /// only when there are some, so a request without them is the bytes it
    /// was before the field existed, and a writer that does not know it
    /// reads the rest and ignores it.
    pub readers: Vec<String>,
}

impl HeldRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.string(&self.from)?;
        out.count(self.shards.len())?;
        for shard in &self.shards {
            shard.write(out)?;
        }
        out.bool(self.commits)?;
        if self.readers.is_empty() {
            return Ok(());
        }
        if self.readers.len() > MAX_HELD_SHARDS {
            return Err(WireError::malformed(
                "a held-shards request",
                "at most 4096 readers",
            ));
        }
        out.count(self.readers.len())?;
        for reader in &self.readers {
            out.string(reader)?;
        }
        Ok(())
    }

    /// Reads a request.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and more than [`MAX_HELD_SHARDS`] shards or
    /// readers.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a held-shards request";
        let from = input.string(WHAT)?;
        let count = input.count(MIN_SHARD_BYTES, WHAT)?;
        if count > MAX_HELD_SHARDS {
            return Err(WireError::malformed(WHAT, "at most 4096 shards"));
        }
        // ALLOC: one entry a shard, at most MAX_HELD_SHARDS.
        let mut shards = Vec::with_capacity(count);
        for _ in 0..count {
            shards.push(ShardRef::read(input, WHAT)?);
        }
        let commits = input.bool(WHAT)?;
        // ALLOC: none from a sender that names no other reader, else one id
        // a reader, at most MAX_HELD_SHARDS.
        let mut readers = Vec::new();
        if input.remaining() > 0 {
            let count = input.count(1, WHAT)?;
            if count > MAX_HELD_SHARDS {
                return Err(WireError::malformed(WHAT, "at most 4096 readers"));
            }
            readers.reserve_exact(count);
            for _ in 0..count {
                readers.push(input.string(WHAT)?);
            }
        }
        Ok(Self {
            from,
            shards,
            commits,
            readers,
        })
    }
}

/// The writer's answer: for each shard of the request, in order, the commit
/// it last published when it holds the shard, the request asks for commits
/// and the answer has room; and where each shard is: held there, held by a
/// node it names (the reader tells that node instead), or not known.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HeldResponse {
    /// One entry a shard of the request.
    pub commits: Vec<Option<Vec<u8>>>,
    /// One entry a shard of the request, or none at all from a writer that
    /// does not say. Written only when there are entries, so an answer
    /// without them is the bytes it was before the field existed, and a
    /// reader that does not know it reads the rest and ignores it.
    pub places: Vec<Place>,
}

/// Where a writer says a shard named to it is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Place {
    /// It does not hold the shard and knows no node that does.
    #[default]
    Unknown,
    /// It holds the shard.
    Held,
    /// It does not hold the shard; the node named does in its place.
    Moved(String),
}

impl HeldResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit, and holders that do
    /// not line up with the commits.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.count(self.commits.len())?;
        for commit in &self.commits {
            match commit {
                Some(commit) => {
                    out.bool(true)?;
                    out.bytes_reference(commit)?;
                }
                None => out.bool(false)?,
            }
        }
        if self.places.is_empty() {
            return Ok(());
        }
        if self.places.len() != self.commits.len() {
            return Err(WireError::malformed(
                "a held-shards answer",
                "one place entry a shard",
            ));
        }
        for place in &self.places {
            match place {
                Place::Unknown => out.byte(0)?,
                Place::Held => out.byte(1)?,
                Place::Moved(node) => {
                    out.byte(2)?;
                    out.string(node)?;
                }
            }
        }
        Ok(())
    }

    /// Reads an answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and more than [`MAX_HELD_SHARDS`] entries.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a held-shards answer";
        let count = input.count(1, WHAT)?;
        if count > MAX_HELD_SHARDS {
            return Err(WireError::malformed(WHAT, "at most 4096 shards"));
        }
        // ALLOC: one entry a shard, at most MAX_HELD_SHARDS.
        let mut commits = Vec::with_capacity(count);
        for _ in 0..count {
            commits.push(if input.bool(WHAT)? {
                // ALLOC: one commit register value, at most the frame.
                Some(input.bytes_reference(WHAT)?.to_vec())
            } else {
                None
            });
        }
        // ALLOC: none from a writer that does not say, else one entry a
        // shard, at most MAX_HELD_SHARDS.
        let mut places = Vec::new();
        if input.remaining() > 0 {
            places.reserve_exact(count);
            for _ in 0..count {
                places.push(match input.byte(WHAT)? {
                    0 => Place::Unknown,
                    1 => Place::Held,
                    2 => Place::Moved(input.string(WHAT)?),
                    _ => return Err(WireError::malformed(WHAT, "a place is 0, 1 or 2")),
                });
            }
        }
        Ok(Self { commits, places })
    }
}
