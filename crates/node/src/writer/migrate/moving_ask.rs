//! A slot move's seal of a shard wherever it is held: by this node's
//! writer when it holds the shard or placement names it, else asked of the
//! node that does over the transport (`internal:serverless/slot_moves/seal`),
//! which seals it there and never asks on. A refusal naming the live
//! holder is asked of that holder once more.

use std::sync::Arc;
#[cfg(all(feature = "reader", feature = "coordinator"))]
use std::time::{Duration, Instant};

use oss_transport::actions::slot_seal::{SealRequest, SealResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_writer::bulk::Purpose;

use crate::writer::WriterRole;
#[cfg(all(feature = "reader", feature = "coordinator"))]
use oss_writer::bulk::IndexInfo;

/// How long a seal asked of another node waits for its answer: a publish
/// of what the shard acknowledged, then one head swap.
#[cfg(all(feature = "reader", feature = "coordinator"))]
const SEAL_WAIT: Duration = Duration::from_secs(30);

/// The most nodes one shard's seal asks: the placed or known holder, then
/// the holder its refusal names.
#[cfg(all(feature = "reader", feature = "coordinator"))]
const HOPS: u32 = 2;

#[cfg(all(feature = "reader", feature = "coordinator"))]
impl WriterRole {
    /// Seals shard `shard` of `index` for a slot move, or lifts its seal
    /// (`sealed` false), on the node that holds it: here when this node
    /// holds it or placement names it, else the node it knows holds it or
    /// placement names, waiting no later than `deadline`. Placement is not
    /// steered: a seal never moves a shard.
    ///
    /// # Errors
    ///
    /// As [`WriterRole::seal_for_move`] here; the node not reached, its
    /// seal refused, or the deadline past.
    pub(crate) fn seal_where_held(
        &self,
        index: &IndexInfo,
        shard: u32,
        sealed: bool,
        deadline: Instant,
    ) -> Result<(), String> {
        let mut ask = if self.held(&index.uuid, shard) {
            None
        } else {
            self.redirect(&index.uuid, shard)
                .or_else(|| match self.routes.owner(index, shard) {
                    oss_writer::bulk::Owner::Node(node) => Some(node),
                    oss_writer::bulk::Owner::Local => None,
                })
        };
        let mut last = String::new();
        for _ in 0..HOPS {
            let refused = match ask.take() {
                None => match self.seal_for_move(index, shard, sealed) {
                    Ok(()) => return Ok(()),
                    Err(refused) => refused,
                },
                Some(node) => {
                    let wait = SEAL_WAIT.min(deadline.saturating_duration_since(Instant::now()));
                    if wait.is_zero() {
                        // ALLOC: error path; one message.
                        return Err(format!(
                            "[{}][{shard}] was not asked of [{node}]: the seal's time ran out",
                            index.name
                        ));
                    }
                    match self.routes.seal_remote(&node, index, shard, sealed, wait) {
                        Ok(()) => return Ok(()),
                        Err(refused) => {
                            if refused.holder.is_none() {
                                self.forget_holder(&index.uuid, shard);
                            }
                            refused
                        }
                    }
                }
            };
            last = refused.reason;
            match refused.holder {
                Some(holder) => {
                    self.learn_holder(index, shard, &holder);
                    ask = Some(holder);
                }
                None => break,
            }
        }
        Err(last)
    }
}

/// Answers a seal another node asks, for a shard it places or knows here.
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
        let refused = |reason: String| SealResponse::Refused {
            reason,
            holder: None,
        };
        let shard = &ask.shard;
        let Ok(number) = u32::try_from(shard.shard) else {
            // ALLOC: error path; one message.
            return refused("a negative shard".to_owned());
        };
        let index = match self.role.resolve_index(&shard.index_name, Purpose::Write) {
            Err(e) => {
                // ALLOC: error path; one message.
                return refused(format!(
                    "the catalog did not answer for [{}]: {}",
                    shard.index_name,
                    e.reason()
                ));
            }
            Ok(Some(index)) if index.uuid == shard.index_uuid => index,
            Ok(_) => {
                // ALLOC: error path; one message.
                return refused(format!(
                    "no index [{}] of uuid [{}] here",
                    shard.index_name, shard.index_uuid
                ));
            }
        };
        if index.layout.is_some() {
            // ALLOC: error path; one message.
            return refused(format!(
                "[{}] has split its shards, whose seal is not built yet",
                index.name
            ));
        }
        if number >= index.shards {
            // ALLOC: error path; one message.
            return refused(format!("[{}] has no shard {number}", index.name));
        }
        match self.role.seal_for_move(&index, number, ask.sealed) {
            Ok(()) => SealResponse::Done,
            Err(e) => SealResponse::Refused {
                reason: e.reason,
                holder: e.holder,
            },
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

#[cfg(test)]
#[path = "moving_ask_tests.rs"]
mod tests;
