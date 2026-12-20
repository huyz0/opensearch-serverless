//! The new owner's handler for a placement prepare: a writer about to hand a
//! busy shard to this node asks it to prepare the shard, and this node
//! answers its process's ephemeral id, or why it will not; and its handler
//! for the word that the head was handed over, which opens the shard.
//!
//! A prepare carries the readers the old holder pushes the shard to, so the
//! new owner pushes its commits to them too.
//! Docs: docs/specs/placement-warm-move, docs/specs/reader-held-shards.

use std::sync::Arc;

use oss_transport::actions::placement::{
    HandedRequest, HandedResponse, MAX_PREPARE_READERS, PrepareRequest, PrepareResponse,
};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use crate::writer::WriterRole;

/// The readers a holder `from` names in its prepare to `to`: its own node
/// first (its reader is fed by its writer, not by a push, and after the move
/// it needs `to`'s pushes), then the readers it pushes the shard to, without
/// `to` (no node pushes to itself) or a repeat, at most
/// [`MAX_PREPARE_READERS`].
#[must_use]
pub fn readers_to_carry(open: Vec<String>, to: &str, from: &str) -> Vec<String> {
    // ALLOC: one id a reader, at most MAX_PREPARE_READERS.
    let mut readers = Vec::with_capacity(open.len().saturating_add(1).min(MAX_PREPARE_READERS));
    if from != to {
        // ALLOC: as above.
        readers.push(from.to_owned());
    }
    for reader in open {
        if readers.len() >= MAX_PREPARE_READERS {
            break;
        }
        if reader != to && reader != from {
            readers.push(reader);
        }
    }
    readers
}

/// Answers placement prepares from this node's writer role.
pub struct PrepareHandler {
    role: Arc<WriterRole>,
    self_id: String,
}

impl PrepareHandler {
    /// A handler preparing shards in `role`, on node `self_id`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>, self_id: &str) -> Self {
        Self {
            role,
            // ALLOC: one id, once at boot.
            self_id: self_id.to_owned(),
        }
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
        let answer = match self.role.prepare_from(
            (&ask.shard.index_name, &ask.shard.index_uuid),
            shard,
            (ask.term, ask.generation),
            Some(ask.from.as_str()).filter(|f| !f.is_empty()),
        ) {
            Ok(ephemeral_id) => {
                // The old holder's readers: this node's own is fed by its
                // writer once it holds the shard.
                self.role.note_readers(
                    &ask.shard.index_name,
                    shard,
                    ask.readers
                        .iter()
                        .map(String::as_str)
                        .filter(|r| *r != self.self_id),
                );
                PrepareResponse {
                    ephemeral_id: Some(ephemeral_id),
                    refused: None,
                }
            }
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

/// Opens shards whose heads were handed to this node, on the old holder's
/// word.
pub struct HandedHandler {
    role: Arc<WriterRole>,
}

impl HandedHandler {
    /// A handler opening handed-over shards in `role`.
    #[must_use]
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self { role }
    }
}

impl Handler for HandedHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let word = HandedRequest::read(&mut Input::new(request.message)).map_err(|e| {
            // ALLOC: error path; one message.
            RemoteException::status(&format!("bad handed request: {e}"), "BAD_REQUEST")
        })?;
        let shard = u32::try_from(word.shard.shard)
            .map_err(|_| RemoteException::status("negative shard", "BAD_REQUEST"))?;
        let opened = self.role.take_handed(
            (&word.shard.index_name, &word.shard.index_uuid),
            shard,
            &word.head,
            u64::try_from(word.generation).ok(),
        );
        HandedResponse { opened }.write(out).map_err(|_| {
            RemoteException::status("the answer is too large to send", "INTERNAL_SERVER_ERROR")
        })
    }
}
