//! The subset rule (ADR 0220 item 5): what one source document, or one
//! record of a source shard's tail, becomes in the target.
//!
//! - an index whose source matches the subset is indexed in the target;
//! - an index whose source no longer matches is a delete in the target
//!   (the document left the subset);
//! - a delete is a delete.
//!
//! Every write carries the source's sequence number plus one as an
//! `external_gte` version, so a copy read before a later tail record, or a
//! record seen twice, never overwrites a newer state, and a delete's
//! tombstone keeps an older copy out.

use oss_doc::mapping::json::parse;
use oss_writer::bulk::{Action, Kind as OpKind, Op};
use oss_writer::index::{Expect, VersionType};

use super::subset::{Kind, Subset};

/// One source document or tail record.
#[derive(Clone, Copy, Debug)]
pub struct Change<'a> {
    /// `_id`.
    pub id: &'a str,
    /// `_routing`, when it had one.
    pub routing: Option<&'a str>,
    /// `_source`; none for a delete.
    pub source: Option<&'a str>,
    /// The source shard's sequence number of this state.
    pub seq_no: i64,
}

/// The target write `change` becomes, for `subset` (none: every document)
/// over the target's field kinds, into index `target`.
///
/// # Errors
///
/// A change with no sequence number, or a source that is not JSON: the
/// migration stops rather than guess.
pub fn plan(
    change: &Change<'_>,
    subset: Option<&Subset>,
    kind: &dyn Fn(&str) -> Option<Kind>,
    target: &str,
) -> Result<Op, String> {
    if change.seq_no < 0 {
        // ALLOC: error path; one message.
        return Err(format!("[{}] has no sequence number", change.id));
    }
    let keep = match (change.source, subset) {
        (None, _) => None,
        (Some(source), None) => Some(source),
        (Some(source), Some(subset)) => {
            let doc = parse(source.as_bytes()).map_err(|e| {
                // ALLOC: error path; one message.
                format!(
                    "[{}] has a source that is not JSON: {}",
                    change.id, e.reason
                )
            })?;
            subset.matches(&doc, kind).then_some(source)
        }
    };
    let action = Action {
        kind: if keep.is_some() {
            OpKind::Index
        } else {
            OpKind::Delete
        },
        index: Some(target.to_owned()), // ALLOC: one name an operation, bounded by the bulk.
        id: Some(change.id.to_owned()), // ALLOC: one id an operation, bounded by the bulk.
        routing: change.routing.map(str::to_owned), // ALLOC: as the id.
        create: false,
        expect: Expect {
            version: change.seq_no.saturating_add(1),
            version_type: VersionType::ExternalGte,
            if_seq_no: oss_writer::index::UNASSIGNED_SEQ_NO,
            if_primary_term: 0,
        },
        // The source's pipelines ran on it already.
        pipeline: Some("_none".to_owned()), // ALLOC: as the id.
        require_alias: false,
        migration: None,
    };
    Ok(Op {
        action,
        // ALLOC: one source an operation, bounded by bulk_bytes.
        source: keep.map(|s| s.as_bytes().to_vec()).unwrap_or_default(),
    })
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
