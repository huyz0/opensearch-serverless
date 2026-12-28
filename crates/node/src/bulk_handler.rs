//! What an owner runs for a bulk another node forwarded to it
//! (`internal:serverless/document/bulk`).
//!
//! The answering side of the shell's forwarded bulk: the group is applied to
//! the shard this node writes exactly as a local group is, and each item's
//! outcome goes back in the group's order.

use std::sync::Arc;

use oss_rest::Exception;
use oss_transport::actions::write::{
    BULK_ACTION, BULK_EXTENDED_ACTION, BulkOperation, BulkOutcome, BulkRequest, BulkResponse,
    Versioned,
};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_writer::bulk::{Action, IndexInfo, ItemResult, Kind, Op, Planned};
use oss_writer::index::{Expect, Outcome, VersionType};

use crate::writer::{Routes, WriterRole};

/// Answers `internal:serverless/document/bulk` on an owner.
pub struct BulkHandler {
    role: Arc<WriterRole>,
    routes: Arc<dyn Routes>,
    node_id: String,
}

impl BulkHandler {
    /// A handler applying groups to `role`, finding indexes through
    /// `routes`, naming `node_id` in its answers.
    pub fn new(role: Arc<WriterRole>, routes: Arc<dyn Routes>, node_id: &str) -> Self {
        Self {
            role,
            routes,
            // ALLOC: one id, once a node.
            node_id: node_id.to_owned(),
        }
    }
}

/// Registers `handler` for forwarded bulks, with the extension and without.
///
/// # Errors
///
/// Either action registered already.
pub(crate) fn register(
    registry: &mut crate::handlers::Registry,
    handler: impl Handler + Clone + 'static,
) -> Result<(), crate::handlers::Duplicate> {
    registry.add(BULK_EXTENDED_ACTION, handler.clone())?;
    registry.add(BULK_ACTION, handler)
}

fn refuse(why: &str, status: &str) -> RemoteException {
    RemoteException::status(why, status)
}

/// The engine's input for one wire operation.
fn op(index: &str, migration: Option<u64>, wire: &mut BulkOperation<'_>) -> Op {
    let kind = if wire.deletion {
        Kind::Delete
    } else {
        Kind::Index
    };
    Op {
        action: Action {
            kind,
            // ALLOC: one name an operation.
            index: Some(index.to_owned()),
            // ALLOC: one id an operation.
            id: Some(wire.id.clone()),
            routing: wire.routing.clone(),
            create: wire.require_absent && !wire.deletion,
            expect: Expect {
                if_seq_no: wire.if_seq_no,
                if_primary_term: wire.if_primary_term,
                ..versioned(wire.version)
            },
            pipeline: None,
            require_alias: false,
            migration,
        },
        // The decoded source moves into the engine's input: held once.
        source: std::mem::take(&mut wire.source).into_owned().into_bytes(),
    }
}

/// The version conditions of an operation the sender gave a version.
fn versioned(version: Option<Versioned>) -> Expect {
    let (version, version_type) = match version {
        None => return Expect::default(),
        Some(Versioned::External(v)) => (v, VersionType::External),
        Some(Versioned::ExternalGte(v)) => (v, VersionType::ExternalGte),
    };
    Expect {
        version,
        version_type,
        ..Expect::default()
    }
}

/// An item's result as the wire carries it.
fn outcome(id: &str, result: ItemResult) -> BulkOutcome {
    match result {
        ItemResult::Written { written, .. } => BulkOutcome {
            id: id.to_owned(),
            failure: None,
            conflict: false,
            retryable: false,
            deletion: matches!(written.outcome, Outcome::Deleted | Outcome::NotFound),
            found: written.outcome == Outcome::Deleted,
            seq_no: written.seq_no,
            primary_term: written.primary_term,
            version: written.version,
            created: written.outcome == Outcome::Created,
        },
        // A noop is decided before an item is forwarded, so no owner answers one.
        ItemResult::Noop {
            version,
            seq_no,
            primary_term,
        } => BulkOutcome {
            id: id.to_owned(),
            seq_no,
            primary_term,
            version,
            ..BulkOutcome::default()
        },
        ItemResult::Failed { status, error } => BulkOutcome {
            id: id.to_owned(),
            failure: Some(crate::cluster_owner::wire_reason(status, error.reason())),
            conflict: status == 409,
            retryable: status == 429,
            ..BulkOutcome::default()
        },
    }
}

impl BulkHandler {
    /// Applies `group`, refusing each item the index's write block stops: a
    /// sender's cached view of the index may be older than this owner's.
    fn apply(&self, index: &IndexInfo, shard: u32, group: &[Planned<'_>]) -> Vec<ItemResult> {
        let refused: Vec<Option<Exception>> = group
            .iter()
            .map(|p| index.write_block.refusal(&p.op.action.kind, &index.name))
            // ALLOC: one entry an operation.
            .collect();
        if refused.iter().all(Option::is_none) {
            return self.role.apply_group(index, shard, group);
        }
        // ALLOC: the items the block lets through, at most the group.
        let allowed: Vec<Planned<'_>> = group
            .iter()
            .zip(&refused)
            .filter(|(_, r)| r.is_none())
            .map(|(p, _)| Planned {
                position: p.position,
                op: p.op,
                id: p.id,
            })
            .collect();
        let mut applied = self.role.apply_group(index, shard, &allowed).into_iter();
        refused
            .into_iter()
            .map(|r| match r {
                Some(error) => ItemResult::Failed { status: 403, error },
                None => applied.next().unwrap_or_else(|| ItemResult::Failed {
                    status: 500,
                    error: Exception::new("illegal_state_exception", "an item went unanswered"),
                }),
            })
            // ALLOC: one result an operation.
            .collect()
    }
}

impl BulkHandler {
    /// Applies a decoded shard bulk: the answer a sender is sent, or the
    /// refusal of the whole request.
    ///
    /// # Errors
    ///
    /// An index the routes do not know or not the one the sender knew, a
    /// shard out of range, a node leaving, or a group the node no longer
    /// owns.
    pub(crate) fn apply_bulk(
        &self,
        mut bulk: BulkRequest<'_>,
    ) -> Result<BulkResponse, RemoteException> {
        let index = self
            .routes
            .index(&bulk.index)
            .ok_or_else(|| refuse("no such index", "NOT_FOUND"))?;
        if bulk.index_uuid.as_ref().is_some_and(|u| *u != index.uuid) {
            return Err(refuse(
                "the index is not the one the sender knew",
                "CONFLICT",
            ));
        }
        let shard = u32::try_from(bulk.shard)
            .ok()
            .filter(|s| *s < index.shards)
            .ok_or_else(|| refuse("shard out of range", "BAD_REQUEST"))?;
        if self.role.retiring() && !self.role.held(&index.uuid, shard) {
            // A node that is stopping opens nothing more: the sender asks the
            // head who holds the shard and places the group there.
            return Err(refuse(
                "this node is leaving [serverless:not_owner][serverless:leaving]",
                "SERVICE_UNAVAILABLE",
            ));
        }
        // ALLOC: one input an operation, bounded by the frame the request came in.
        let ops: Vec<Op> = bulk
            .operations
            .iter_mut()
            .map(|w| op(&bulk.index, bulk.migration, w))
            .collect();
        let group: Vec<Planned<'_>> = ops
            .iter()
            .zip(&bulk.operations)
            .enumerate()
            .map(|(position, (op, wire))| Planned {
                position,
                op,
                id: wire.id.as_str(),
            })
            // ALLOC: one entry an operation.
            .collect();
        let results = self.apply(&index, shard, &group);
        // A shard this node handed back: the whole group is refused with the
        // mark a sender reads as "not the owner", so it asks the new one.
        if let Some(ItemResult::Failed { error, .. }) = results.first()
            && error.kind() == crate::writer::NOT_OWNER
            && results.iter().all(
                |r| matches!(r, ItemResult::Failed { error, .. } if error.kind() == crate::writer::NOT_OWNER),
            )
        {
            return Err(refuse(
                // ALLOC: error path; one message.
                &format!(
                    "{} {}",
                    error.reason(),
                    crate::cluster_owner::NOT_OWNER_MARK
                ),
                "SERVICE_UNAVAILABLE",
            ));
        }
        let refreshed = bulk.refresh && self.role.refresh(&index, shard).is_ok();
        Ok(BulkResponse {
            owner_node_id: self.node_id.clone(),
            outcomes: bulk
                .operations
                .iter()
                .zip(results)
                .map(|(wire, result)| outcome(&wire.id, result))
                // ALLOC: one outcome an operation.
                .collect(),
            refreshed,
        })
    }
}

impl Handler for BulkHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let bulk = BulkRequest::read(&mut Input::new(request.message))
            .map_err(|_| refuse("malformed forwarded bulk", "BAD_REQUEST"))?;
        let response = self.apply_bulk(bulk)?;
        response.write(out).map_err(|_| {
            refuse(
                "the answer is larger than a transport frame",
                "INTERNAL_SERVER_ERROR",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster_owner::{REFUSED_MARK, UNAVAILABLE_MARK, UNREACHED_MARK};

    fn failed(status: u16, reason: &str) -> ItemResult {
        ItemResult::Failed {
            status,
            error: Exception::new("node_log_exception", reason),
        }
    }

    // Spec: docs/specs/forward-status/SPEC.md AC-1
    #[test]
    fn only_a_503_is_marked_unavailable_on_the_wire() {
        let marked = outcome("1", failed(503, "no epoch")).failure.unwrap();
        assert_eq!(marked, format!("no epoch {UNAVAILABLE_MARK}"));
        assert_eq!(
            outcome("1", failed(500, "no epoch")).failure.unwrap(),
            "no epoch"
        );
        let conflict = outcome("1", failed(409, "no epoch"));
        assert!(conflict.conflict && conflict.failure.as_deref() == Some("no epoch"));
        assert!(outcome("1", failed(429, "busy")).retryable);
    }

    // Spec: docs/specs/forward-status/SPEC.md AC-2
    #[test]
    fn a_mark_of_this_nodes_own_onward_forward_is_not_passed_back() {
        for mark in [REFUSED_MARK, UNREACHED_MARK] {
            let onward = failed(503, &format!("the forward failed: Refused {mark}"));
            assert_eq!(
                outcome("1", onward).failure.unwrap(),
                format!("the forward failed: Refused {UNAVAILABLE_MARK}")
            );
        }
        let two_hops = failed(503, &format!("no epoch {UNAVAILABLE_MARK}"));
        assert_eq!(
            outcome("1", two_hops).failure.unwrap(),
            format!("no epoch {UNAVAILABLE_MARK}"),
            "marked once"
        );
    }

    // Spec: docs/specs/forward-status/SPEC.md AC-3
    #[test]
    fn a_document_that_ends_with_the_mark_does_not_turn_a_400_into_a_503() {
        let quoted = failed(400, &format!("failed to parse [{UNAVAILABLE_MARK}"));
        let sent = outcome("1", quoted).failure.unwrap();
        assert!(!sent.ends_with(UNAVAILABLE_MARK), "{sent}");
        let quoted = failed(400, &format!("bad value {UNAVAILABLE_MARK}"));
        assert_eq!(outcome("1", quoted).failure.unwrap(), "bad value");
    }
}
