//! A forwarded bulk group's items on the wire, and their outcomes back.

use oss_rest::{Exception, Meta};
use oss_transport::actions::write::{BulkOperation, BulkOutcome, Versioned};
use oss_writer::bulk::{IndexInfo, ItemResult, Kind, Planned};
use oss_writer::index::{Outcome, VersionType, Written};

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
        version: match a.expect.version_type {
            VersionType::Internal => None,
            VersionType::External => Some(Versioned::External(a.expect.version)),
            VersionType::ExternalGte => Some(Versioned::ExternalGte(a.expect.version)),
        },
    })
}

/// The type the owner refused a write into a frozen or sealed slot with,
/// kept through the forward so a client tells a move from an outage.
fn slot_move_kind(reason: &str) -> Option<&'static str> {
    use crate::writer::migrate::moving::{FROZEN, SEALED};
    [FROZEN, SEALED]
        .into_iter()
        .find(|kind| reason.starts_with(kind))
}

pub(super) fn result_of(outcome: &BulkOutcome, index: &IndexInfo, shard: u32) -> ItemResult {
    if let Some(reason) = &outcome.failure {
        let unavailable = reason.ends_with(super::UNAVAILABLE_MARK);
        let (status, kind) = if outcome.conflict {
            (409, "version_conflict_engine_exception")
        } else if outcome.retryable {
            (429, "es_rejected_execution_exception")
        } else if unavailable {
            (
                503,
                slot_move_kind(reason).unwrap_or("unavailable_shards_exception"),
            )
        } else {
            (500, "forwarded_write_exception")
        };
        return ItemResult::Failed {
            status,
            // The mark is this cluster's own; the client reads the reason.
            // ALLOC: one reason an item that failed.
            error: Exception::new(kind, super::without_marks(reason).to_owned())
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

/// The migration run generation `group` carries, the same for every item
/// of it; `Err` for a group that mixes them, which no sender builds.
pub(super) fn migration_of(group: &[Planned<'_>]) -> Result<Option<u64>, &'static str> {
    let first = group.first().and_then(|item| item.op.action.migration);
    if group.iter().all(|item| item.op.action.migration == first) {
        Ok(first)
    } else {
        Err("a forwarded group mixes migration runs")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(failure: &str) -> (u16, String) {
        answer_with(failure, false, false)
    }

    fn answer_with(failure: &str, conflict: bool, retryable: bool) -> (u16, String) {
        let info = IndexInfo {
            name: "logs".to_owned(),
            uuid: "logs-uuid".to_owned(),
            shards: 1,
            layout: None,
            partition_size: 1,
            routing_shards: 1,
            routing_required: false,
            write_block: Default::default(),
            read_block: false,
            split_max_bytes: None,
            min_copies: None,
            spare: None,
            copy_gate: None,
            quorum_logged: false,
            caps: oss_format::EngineCaps::HYBRID,
            default_pipeline: None,
            final_pipeline: None,
            merge: Default::default(),
        };
        let outcome = BulkOutcome {
            failure: Some(failure.to_owned()),
            conflict,
            retryable,
            ..BulkOutcome::default()
        };
        match result_of(&outcome, &info, 0) {
            ItemResult::Failed { status, error } => {
                assert!(
                    !error.reason().contains("[serverless:"),
                    "the mark is not shown"
                );
                (status, error.kind().to_owned())
            }
            other => panic!("{other:?}"),
        }
    }

    // Spec: docs/specs/forward-status/SPEC.md AC-1
    #[test]
    fn an_owners_unavailable_answer_stays_a_503_through_the_forward() {
        let marked = format!("no epoch {}", super::super::UNAVAILABLE_MARK);
        assert_eq!(
            answer(&marked),
            (503, "unavailable_shards_exception".to_owned())
        );
        assert_eq!(
            answer("no epoch"),
            (500, "forwarded_write_exception".to_owned())
        );
        assert_eq!(answer_with(&marked, true, false).0, 409);
        for kind in ["serverless_slot_frozen", "serverless_slot_sealed"] {
            let moving = format!("{kind}: [x][0] moves {}", super::super::UNAVAILABLE_MARK);
            assert_eq!(answer(&moving), (503, kind.to_owned()));
        }
        assert_eq!(answer_with(&marked, false, true).0, 429);
    }
}
