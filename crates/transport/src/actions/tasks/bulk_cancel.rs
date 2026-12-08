//! Signed requests for cancellation and completion on an owning node.

use super::TaskResponse;
use crate::error::WireError;
use crate::stream::{Input, Output};

/// Changes the addressed node's local registry or waits on a receipt from it.
pub const BULK_CANCEL_ACTION: &str = "internal:serverless/tasks/cancel_matching";

const MAX_IDS: usize = 2_048;
const WHAT: &str = "task cancellation";

/// A request scoped to one registry by the coordinating node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BulkCancelRequest {
    /// Apply the cancellation and return the relevant task records and IDs.
    Cancel {
        /// One local task number, or every matching task.
        number: Option<i64>,
        /// Comma-separated action patterns.
        actions: Option<String>,
        /// The authenticated user of the original request.
        viewer: String,
        /// The request filters by a parent, which top-level entries lack.
        parent_filtered: bool,
    },
    /// Wait for the tasks identified by the earlier receipt. No mutation.
    Wait {
        /// Local task numbers selected by the cancellation.
        ids: Vec<u64>,
        /// The authenticated user of the original request.
        viewer: String,
    },
}

impl BulkCancelRequest {
    /// Encodes a cancellation or completion request.
    ///
    /// # Errors
    ///
    /// A request past the transport limit or an invalid task number.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        match self {
            Self::Cancel {
                number,
                actions,
                viewer,
                parent_filtered,
            } => {
                out.bool(false)?;
                out.string(viewer)?;
                out.bool(number.is_some())?;
                if let Some(number) = number {
                    out.long(*number)?;
                }
                out.optional_string(actions.as_deref())?;
                out.bool(*parent_filtered)
            }
            Self::Wait { ids, viewer } => {
                out.bool(true)?;
                out.string(viewer)?;
                write_ids(out, ids)
            }
        }
    }

    /// Decodes a cancellation or completion request.
    ///
    /// # Errors
    ///
    /// Malformed or out-of-bounds fields.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        let wait = input.bool(WHAT)?;
        let viewer = input.string(WHAT)?;
        if wait {
            return Ok(Self::Wait {
                ids: read_ids(input)?,
                viewer,
            });
        }
        let number = input.bool(WHAT)?.then(|| input.long(WHAT)).transpose()?;
        let actions = input.optional_string(WHAT)?;
        let parent_filtered = input.bool(WHAT)?;
        Ok(Self::Cancel {
            number,
            actions,
            viewer,
            parent_filtered,
        })
    }
}

/// The owner's outcome and the task numbers selected by a cancellation.
#[derive(Debug)]
pub struct BulkCancelResponse {
    /// The HTTP-compatible outcome.
    pub response: TaskResponse,
    /// The bounded list to use for a subsequent completion wait.
    pub ids: Vec<u64>,
}

impl BulkCancelResponse {
    /// Encodes the outcome.
    ///
    /// # Errors
    ///
    /// A body, ID list or ID past its wire bound.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        self.response.write(out)?;
        write_ids(out, &self.ids)
    }

    /// Decodes the outcome.
    ///
    /// # Errors
    ///
    /// Malformed or out-of-bounds fields.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        let response = TaskResponse::read(input)?;
        if response.body.len() > super::MAX_BODY {
            return Err(WireError::too_large(
                WHAT,
                super::MAX_BODY,
                response.body.len(),
            ));
        }
        Ok(Self {
            response,
            ids: read_ids(input)?,
        })
    }
}

fn read_ids(input: &mut Input<'_>) -> Result<Vec<u64>, WireError> {
    let count = input.count(8, WHAT)?;
    if count > MAX_IDS {
        return Err(WireError::too_large(WHAT, MAX_IDS, count));
    }
    // ALLOC: at most MAX_IDS task identifiers from the checked receipt count.
    let mut ids = Vec::with_capacity(count);
    for _ in 0..count {
        let id = u64::try_from(input.long(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a negative task number"))?;
        ids.push(id);
    }
    Ok(ids)
}

fn write_ids(out: &mut Output<'_>, ids: &[u64]) -> Result<(), WireError> {
    if ids.len() > MAX_IDS {
        return Err(WireError::too_large(WHAT, MAX_IDS, ids.len()));
    }
    out.count(ids.len())?;
    for &id in ids {
        out.long(
            i64::try_from(id).map_err(|_| WireError::malformed(WHAT, "a task number past i64"))?,
        )?;
    }
    Ok(())
}
