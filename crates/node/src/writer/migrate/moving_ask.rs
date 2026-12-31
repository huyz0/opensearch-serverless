//! A slot move's seal of a shard wherever it is held: by this node's
//! writer when the shard is placed here, else asked of its owner over the
//! transport (`internal:serverless/slot_moves/seal`), which seals it there
//! and never asks on.

use std::sync::Arc;
use std::time::Duration;

use oss_transport::actions::slot_seal::{SealRequest, SealResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_writer::bulk::{IndexInfo, Owner};

use crate::writer::WriterRole;

/// How long a seal asked of another node waits for its answer: a publish
/// of what the shard acknowledged, then one head swap.
const SEAL_WAIT: Duration = Duration::from_secs(30);

impl WriterRole {
    /// Seals shard `shard` of `index` for a slot move, or lifts its seal
    /// (`sealed` false), on the node that holds it: here, or asked of the
    /// owner this node's placement names.
    ///
    /// # Errors
    ///
    /// As [`WriterRole::seal_for_move`] here; the owner not reached or its
    /// seal refused there.
    pub(crate) fn seal_where_held(
        &self,
        index: &IndexInfo,
        shard: u32,
        sealed: bool,
    ) -> Result<(), String> {
        match self.owner(index, shard) {
            Owner::Local => self.seal_for_move(index, shard, sealed),
            Owner::Node(node) => self
                .routes
                .seal_remote(&node, index, shard, sealed, SEAL_WAIT),
        }
    }
}

/// Answers a seal asked by another node, for a shard placed here.
pub struct SealHandler {
    role: Arc<WriterRole>,
}

impl SealHandler {
    /// A handler sealing shards held by `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }

    /// The answer to `ask`: sealed here, never asked of a further node.
    #[must_use]
    pub fn answer(&self, ask: &SealRequest) -> SealResponse {
        let shard = &ask.shard;
        let Ok(number) = u32::try_from(shard.shard) else {
            return SealResponse::Refused("a negative shard".to_owned());
        };
        let index = match self.role.index_info(&shard.index_name) {
            Some(index) if index.uuid == shard.index_uuid && index.layout.is_none() => index,
            Some(index) if index.uuid == shard.index_uuid => {
                // ALLOC: error path; one message.
                return SealResponse::Refused(format!(
                    "[{}] has split its shards, whose seal is not built yet",
                    index.name
                ));
            }
            _ => {
                // ALLOC: error path; one message.
                return SealResponse::Refused(format!(
                    "no index [{}] of uuid [{}] here",
                    shard.index_name, shard.index_uuid
                ));
            }
        };
        if number >= index.shards {
            // ALLOC: error path; one message.
            return SealResponse::Refused(format!("[{}] has no shard {number}", index.name));
        }
        match self.role.seal_for_move(&index, number, ask.sealed) {
            Ok(()) => SealResponse::Done,
            Err(why) => SealResponse::Refused(why),
        }
    }
}

impl Handler for SealHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = SealRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad seal request: {e}"), "BAD_REQUEST")
        })?;
        self.answer(&ask).write(out).map_err(|_| {
            RemoteException::status("the answer could not be written", "INTERNAL_SERVER_ERROR")
        })
    }
}
