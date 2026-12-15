//! A forwarded bulk group's items on the wire, and their outcomes back.

use oss_rest::{Exception, Meta};
use oss_transport::actions::write::{BulkOperation, BulkOutcome};
use oss_writer::bulk::{IndexInfo, ItemResult, Kind, Planned};
use oss_writer::index::{Outcome, Written};

pub(super) fn failed_all(
    group: &[Planned<'_>],
    status: u16,
    kind: &'static str,
    reason: &str,
) -> Vec<ItemResult> {
    group
        .iter()
        .map(|_| ItemResult::Failed {
            status,
            error: Exception::new(kind, reason),
        })
        // ALLOC: one result an item of the group.
        .collect()
}

/// The wire form of one item, or why it cannot be sent.
pub(super) fn operation<'i>(item: &'i Planned<'_>) -> Result<BulkOperation<'i>, &'static str> {
    let a = &item.op.action;
    let deletion = match a.kind {
        Kind::Update => return Err("an update cannot be forwarded"),
        Kind::Delete => true,
        Kind::Index | Kind::Create => false,
    };
    // Borrowed from the parsed item: the request is encoded before the
    // item is dropped, so the source is held once.
    let source = if deletion {
        std::borrow::Cow::Borrowed("")
    } else {
        std::borrow::Cow::Borrowed(
            std::str::from_utf8(&item.op.source)
                .map_err(|_| "the document source is not valid UTF-8")?,
        )
    };
    Ok(BulkOperation {
        // ALLOC: one id an item.
        id: item.id.to_owned(),
        source,
        deletion,
        if_seq_no: a.expect.if_seq_no,
        if_primary_term: a.expect.if_primary_term,
        require_absent: a.kind == Kind::Create || a.create,
        routing: a.routing.clone(),
    })
}

pub(super) fn result_of(outcome: &BulkOutcome, index: &IndexInfo, shard: u32) -> ItemResult {
    if let Some(reason) = &outcome.failure {
        let (status, kind) = if outcome.conflict {
            (409, "version_conflict_engine_exception")
        } else if outcome.retryable {
            (429, "es_rejected_execution_exception")
        } else {
            (500, "forwarded_write_exception")
        };
        return ItemResult::Failed {
            status,
            error: Exception::new(kind, reason.clone())
                // ALLOC: three short fields an item that failed.
                .with_meta("index", Meta::Str(index.name.clone()))
                .with_meta("shard", Meta::Str(shard.to_string()))
                .with_meta("index_uuid", Meta::Str(index.uuid.clone())),
        };
    }
    let kind = match (outcome.deletion, outcome.found, outcome.created) {
        (true, true, _) => Outcome::Deleted,
        (true, false, _) => Outcome::NotFound,
        (false, _, true) => Outcome::Created,
        (false, _, false) => Outcome::Updated,
    };
    ItemResult::Written {
        written: Written {
            outcome: kind,
            version: outcome.version,
            seq_no: outcome.seq_no,
            primary_term: outcome.primary_term,
        },
        forced_refresh: false,
    }
}
