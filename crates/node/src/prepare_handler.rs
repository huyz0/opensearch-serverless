//! The new owner's handler for a placement prepare: a writer about to hand a
//! busy shard to this node asks it to prepare the shard, and this node
//! answers its process's ephemeral id, or why it will not.
//! Docs: docs/specs/placement-warm-move.

use std::sync::Arc;

use oss_transport::actions::placement::{PrepareRequest, PrepareResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use crate::writer::WriterRole;

/// Answers placement prepares from this node's writer role.
pub struct PrepareHandler {
    role: Arc<WriterRole>,
}

impl PrepareHandler {
    /// A handler preparing shards in `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }
}

impl Handler for PrepareHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = PrepareRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad prepare request: {e}"), "BAD_REQUEST")
        })?;
        let shard = u32::try_from(ask.shard.shard)
            .map_err(|_| RemoteException::status("negative shard", "BAD_REQUEST"))?;
        let answer = match self.role.prepare(
            (&ask.shard.index_name, &ask.shard.index_uuid),
            shard,
            ask.term,
            ask.generation,
        ) {
            Ok(ephemeral_id) => PrepareResponse {
                ephemeral_id: Some(ephemeral_id),
                refused: None,
            },
            Err(why) => PrepareResponse {
                ephemeral_id: None,
                refused: Some(why),
            },
        };
        answer.write(out).map_err(|_| {
            RemoteException::status("the answer is too large to send", "INTERNAL_SERVER_ERROR")
        })
    }
}
