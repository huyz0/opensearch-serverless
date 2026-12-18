//! The state role's two actions ([ADR 0904]): a replica message to a peer
//! (`internal:serverless/state/replica`, answered at once with nothing) and
//! a client call to a group (`internal:serverless/state/call`, answered
//! with the group's reply). Both carry `version | group | body`; the body
//! is the state crate's own byte form, which this crate never reads.
//!
//! Only Rust nodes speak them; a Java node answers with an unknown-action
//! refusal.
//!
//! [ADR 0904]: ../../../../docs/adr/0904-the-state-role-speaks-over-the-transport.md

use crate::error::WireError;
use crate::stream::{Input, Output, TaskId};

/// `internal:serverless/state/replica`.
pub const REPLICA_ACTION: &str = "internal:serverless/state/replica";

/// `internal:serverless/state/call`.
pub const CALL_ACTION: &str = "internal:serverless/state/call";

/// `internal:serverless/state/backup`: the root group's leader asks a data
/// group's leader to export and upload its snapshot for a backup set; the
/// answer comes at once and the work goes on until asked again.
pub const BACKUP_ACTION: &str = "internal:serverless/state/backup";

/// Both actions, for registering and for lanes.
pub const ACTIONS: [&str; 2] = [REPLICA_ACTION, CALL_ACTION];

/// The frame version this node writes and reads.
pub const VERSION: u8 = 1;

/// The most body bytes one frame carries: a batch, a snapshot piece or one
/// register value with room for the rest of the message. The server's
/// frame cap must be above it.
pub const MAX_BODY_BYTES: usize = 20 << 20;

/// One request or answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StateFrame {
    /// The parent task.
    pub parent: TaskId,
    /// The group the body is for.
    pub group: u64,
    /// The body.
    pub body: Vec<u8>,
}

impl StateFrame {
    /// Writes the frame.
    ///
    /// # Errors
    ///
    /// [`WireError::TooLarge`] for a body past [`MAX_BODY_BYTES`] or past
    /// the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        if self.body.len() > MAX_BODY_BYTES {
            return Err(WireError::too_large(
                "a state frame",
                MAX_BODY_BYTES,
                self.body.len(),
            ));
        }
        self.parent.write(out)?;
        out.byte(VERSION)?;
        out.long(i64::from_le_bytes(self.group.to_le_bytes()))?;
        out.bytes_reference(&self.body)
    }

    /// Reads a frame.
    ///
    /// # Errors
    ///
    /// [`WireError::Malformed`] for another version or bytes left over;
    /// [`WireError::TooLarge`] for a body past [`MAX_BODY_BYTES`].
    pub fn read(input: &mut Input<'_>) -> Result<Self, WireError> {
        const WHAT: &str = "a state frame";
        let parent = TaskId::read(input)?;
        if input.byte(WHAT)? != VERSION {
            return Err(WireError::malformed(WHAT, "a known version"));
        }
        let group = u64::from_le_bytes(input.long(WHAT)?.to_le_bytes());
        let body = input.bytes_reference(WHAT)?;
        if body.len() > MAX_BODY_BYTES {
            return Err(WireError::too_large(WHAT, MAX_BODY_BYTES, body.len()));
        }
        input.finish(WHAT)?;
        Ok(Self {
            parent,
            group,
            // ALLOC: one frame body, at most MAX_BODY_BYTES (checked above).
            body: body.to_vec(),
        })
    }

    /// The answer a replica message gets: nothing, at once.
    pub fn ack(out: &mut Output<'_>) -> Result<(), WireError> {
        out.byte(0)
    }
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
