//! A shard's writer tells the owner of a managed index that the shard's
//! document count reached the threshold the index's policy waits on:
//! `ThresholdRequest` and its answer.
//!
//! The writer holds each commit's manifest, and with it the shard's live
//! document count, at no request. The owner of the managed index (the
//! rendezvous winner on its name, as the index state management scheduler
//! picks it) verifies the index's whole count and, when the policy's
//! condition is met, evaluates the index at once. The answer says whether the
//! writer may stop telling it of this shard until the count moves on.
//!
//! The action exists only between Rust nodes; a Java node answers it with an
//! unknown-action refusal, and the writer treats that as not settled.

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/ism/threshold`.
pub const THRESHOLD_ACTION: &str = "internal:serverless/ism/threshold";

/// A writer naming a shard whose live document count reached the threshold.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ThresholdRequest {
    /// The managed index's name.
    pub index: String,
    /// Its uuid, so a deleted and recreated name is not confused.
    pub uuid: String,
    /// The shard.
    pub shard: i32,
    /// The live documents of the shard's last commit.
    pub docs: u64,
}

impl ThresholdRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit, and a count past a
    /// signed long.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        let docs = i64::try_from(self.docs).map_err(|_| {
            WireError::malformed("a threshold request", "a count within a signed long")
        })?;
        out.string(&self.index)?;
        out.string(&self.uuid)?;
        out.vint(self.shard)?;
        out.vlong(docs)
    }

    /// Reads a request.
    ///
    /// # Errors
    ///
    /// As the reads it makes, and a negative shard or count.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a threshold request";
        let index = input.string(WHAT)?;
        let uuid = input.string(WHAT)?;
        let shard = input.vint(WHAT)?;
        let docs = input.vlong(WHAT)?;
        if shard < 0 {
            return Err(WireError::malformed(WHAT, "a shard of zero or more"));
        }
        let docs = u64::try_from(docs)
            .map_err(|_| WireError::malformed(WHAT, "a count of zero or more"))?;
        Ok(Self {
            index,
            uuid,
            shard,
            docs,
        })
    }
}

/// The owner's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ThresholdResponse {
    /// The owner needs nothing more from the writer for this shard until its
    /// count moves on: the index is not waiting on a count, or the condition
    /// was met and the index is being evaluated.
    pub settled: bool,
    /// When not settled: the count of the shard at which to tell the owner
    /// again, so the writer does not repeat itself at every commit. Zero when
    /// settled.
    pub next: u64,
}

impl ThresholdResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        let next = i64::try_from(self.next).map_err(|_| {
            WireError::malformed("a threshold answer", "a count within a signed long")
        })?;
        out.bool(self.settled)?;
        out.vlong(next)
    }

    /// Reads an answer.
    ///
    /// # Errors
    ///
    /// As the read it makes.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a threshold answer";
        let settled = input.bool(WHAT)?;
        let next = u64::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a count of zero or more"))?;
        Ok(Self { settled, next })
    }
}
