//! A task read or cancel forwarded to the node that runs the task.
//!
//! A task lives in the memory of the node that took its request, so a
//! `GET /_tasks/{id}` that reaches another node is sent to the one the id
//! names. The call is this project's own: no Java node sends or answers it.

pub mod bulk_cancel;

use crate::error::WireError;
use crate::stream::{Input, Output};

/// `internal:serverless/tasks/call`.
pub const TASKS_ACTION: &str = "internal:serverless/tasks/call";

/// Delete one retained task result with the same task-number and viewer encoding.
pub const TASK_DELETE_RESULT_ACTION: &str = "internal:serverless/tasks/delete_result";

/// The number a listing request carries; no task has it.
pub const LIST: u64 = 0;

/// The most bytes of an answer's body.
const MAX_BODY: usize = 1 << 17;

/// A read or a cancel of one task, or (number 0) a listing of the node's running tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRequest {
    /// Cancel the task rather than read it.
    pub cancel: bool,
    /// The task's number on the node that runs it.
    pub number: u64,
    /// For a listing (number 0): the action patterns to keep, none for all. Sent
    /// only with number 0, so a call an older node sent reads as before.
    pub actions: Option<String>,
    /// The user the caller acts as, written last and only when there is one:
    /// a task owned by a user is listed, read and cancelled only for them. A
    /// call without it, an older node's included, reads as none, which sees
    /// no owned task.
    pub viewer: Option<String>,
}

impl TaskRequest {
    /// Writes the request.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.bool(self.cancel)?;
        out.vlong(
            i64::try_from(self.number)
                .map_err(|_| WireError::malformed("a task request", "the number is past i64"))?,
        )?;
        if self.number == LIST {
            out.optional_string(self.actions.as_deref())?;
        }
        if let Some(viewer) = &self.viewer {
            out.string(viewer)?;
        }
        Ok(())
    }

    /// The request for a listing of a node's running tasks.
    #[must_use]
    pub fn list(actions: Option<&str>) -> Self {
        Self {
            cancel: false,
            number: LIST,
            actions: actions.map(str::to_owned),
            viewer: None,
        }
    }

    /// The request, made for the user `viewer`.
    #[must_use]
    pub fn for_viewer(mut self, viewer: Option<&str>) -> Self {
        self.viewer = viewer.map(str::to_owned);
        self
    }

    /// Reads a request.
    ///
    /// # Errors
    ///
    /// As the reads it makes; a negative number is malformed.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a task request";
        let cancel = input.bool(WHAT)?;
        let number = u64::try_from(input.vlong(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a negative number"))?;
        let actions = if number == LIST {
            input.optional_string(WHAT)?
        } else {
            None
        };
        let viewer = if input.remaining() > 0 {
            Some(input.string(WHAT)?)
        } else {
            None
        };
        Ok(Self {
            cancel,
            number,
            actions,
            viewer,
        })
    }
}

/// Deletes a retained result over the separate signed transport action.
pub struct DeleteTaskResultRequest {
    /// The signed REST task number. Negative values can never name local work.
    pub number: i64,
    /// The identity vouchsafed by the sending node.
    pub viewer: Option<String>,
}

impl DeleteTaskResultRequest {
    /// Writes the signed number and optional viewer.
    ///
    /// # Errors
    ///
    /// The write limit was reached.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        out.long(self.number)?;
        out.optional_string(self.viewer.as_deref())
    }

    /// Reads the signed number and optional viewer.
    ///
    /// # Errors
    ///
    /// The input is truncated or the viewer is malformed.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a task result deletion";
        Ok(Self {
            number: input.long(WHAT)?,
            viewer: input.optional_string(WHAT)?,
        })
    }
}

/// The REST answer the node that runs the task gave.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskResponse {
    /// The HTTP status.
    pub status: u16,
    /// The JSON body.
    pub body: String,
}

impl TaskResponse {
    /// Writes the answer.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] past the writer's limit or `MAX_BODY`.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        if self.body.len() > MAX_BODY {
            return Err(WireError::too_large(
                "a task answer",
                MAX_BODY,
                self.body.len(),
            ));
        }
        out.vint(i32::from(self.status))?;
        out.string(&self.body)
    }

    /// Reads an answer.
    ///
    /// # Errors
    ///
    /// As the reads it makes; a status outside HTTP's is malformed.
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a task answer";
        let status = u16::try_from(input.vint(WHAT)?)
            .map_err(|_| WireError::malformed(WHAT, "a status past HTTP's"))?;
        if !(100..600).contains(&status) {
            return Err(WireError::malformed(WHAT, "a status past HTTP's"));
        }
        Ok(Self {
            status,
            body: input.string(WHAT)?,
        })
    }
}
