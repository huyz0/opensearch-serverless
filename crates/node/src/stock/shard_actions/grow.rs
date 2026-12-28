//! A shard bulk whose writes add fields to the index's mapping.
//!
//! A Java primary sends a write's mapping update to the cluster manager and
//! waits for its own state to hold it before it indexes the document; the
//! items after it wait too. Here the writer's shards are gated on the
//! cluster's mapping: the writer stops a group at a write whose new fields
//! the mapping does not hold (`GROWTH_MARK`, with the update), and answers
//! the group's later writes as deferred (`DEFERRED_MARK`) without applying
//! them. The update then goes to the manager through a [`Grow`], with no
//! writer slot held, and the group goes on from the stopped write. A
//! refused update fails that write alone, as Java fails the item.

use std::time::Instant;

use oss_stock_wire::shard::ShardId;
use oss_transport::actions::write::{BulkOperation, BulkOutcome, BulkRequest};
use oss_transport::exception::RemoteException;
use oss_transport::stream::TaskId;
use oss_writer::index::{DEFERRED_MARK, GROWTH_MARK};
use oss_writer::mapping::Mapping;

use super::mapping_put::{AutoPut, GrowError, mapper};
use super::{Shards, refuse};

/// Puts a write's new fields in the cluster's mapping.
pub(crate) trait Grow: Send + Sync {
    /// Returns once this node's state holds every field of `addition` in
    /// the mapping of `index` (uuid `uuid`), or `until` passed.
    ///
    /// # Errors
    ///
    /// Why the fields are not held: the write that brought them fails.
    fn grow(
        &self,
        index: &str,
        uuid: &str,
        addition: &Mapping,
        until: Instant,
    ) -> Result<(), GrowError>;
}

impl Grow for AutoPut {
    fn grow(
        &self,
        index: &str,
        uuid: &str,
        addition: &Mapping,
        until: Instant,
    ) -> Result<(), GrowError> {
        AutoPut::grow(self, index, uuid, addition, until)
    }
}

/// One operation's answer: the writer's, or the failure of its update.
pub(super) enum Answer {
    Applied(BulkOutcome),
    Failed(RemoteException),
}

/// What a shard bulk did, an answer an operation in order.
pub(super) struct Applied {
    pub(super) answers: Vec<Answer>,
    pub(super) refreshed: bool,
}

/// Applies `operations` to `shard`, putting the new fields of a write the
/// writer stopped at through `grow` and going on from it, until every
/// operation has an answer. Each round answers at least one more
/// operation, so there are at most twice as many rounds as operations.
///
/// # Errors
///
/// The writer refusing the whole request, or answering other operations
/// than it was sent.
pub(super) fn bulk(
    shards: &dyn Shards,
    grow: Option<&dyn Grow>,
    shard: &ShardId,
    operations: &[BulkOperation<'static>],
    (refresh, until): (bool, Instant),
) -> Result<Applied, RemoteException> {
    // ALLOC: one answer an operation of a request the transport bounded.
    let mut answers = Vec::with_capacity(operations.len());
    let mut refreshed = false;
    let mut from = 0;
    // The operation whose fields were last put through `grow`.
    let mut grown_at = None;
    while let Some(rest) = operations.get(from..).filter(|r| !r.is_empty()) {
        let answer = shards.bulk(BulkRequest {
            migration: None,
            parent: TaskId::EMPTY,
            // ALLOC: the index name and uuid, once a round.
            index: shard.index.name.clone(),
            shard: shard.id,
            // ALLOC: a borrowed view of each operation left, once a round.
            operations: rest.iter().map(borrowed).collect(),
            refresh,
            // ALLOC: as above.
            index_uuid: Some(shard.index.uuid.clone()),
            steered: false,
            tail_push: false,
        })?;
        check_outcomes(&answer.outcomes, rest)?;
        refreshed = answer.refreshed;
        let mut outcomes = answer.outcomes.into_iter();
        let mut stopped = None;
        for outcome in outcomes.by_ref() {
            if growth(&outcome).is_some() || deferred(&outcome) {
                stopped = Some(outcome);
                break;
            }
            answers.push(Answer::Applied(outcome));
        }
        let Some(stopped) = stopped else { break };
        // Everything after the stop is sent again, so none of it may have
        // been applied.
        if let Some(applied) = outcomes.find(|o| !deferred(o)) {
            return Err(refuse::illegal_state(format!(
                "the writer stopped at [{}] but answered [{}] after it",
                stopped.id, applied.id
            )));
        }
        let at = answers.len();
        let Some(update) = growth(&stopped) else {
            return Err(refuse::illegal_state(format!(
                "the writer deferred [{}] with no write stopped before it",
                stopped.id
            )));
        };
        if grown_at == Some(at) {
            // The grower found the fields held, yet the shard, parsing the
            // write against the cluster's mapping, still stops at it.
            answers.push(Answer::Failed(mapper(&format!(
                "the mapping of [{}] still lacks fields of [{}] after its update was held",
                shard.index.name, stopped.id
            ))));
            from = at.saturating_add(1);
            continue;
        }
        match put(grow, shard, update, until) {
            Ok(()) => {
                grown_at = Some(at);
                from = at;
            }
            Err(e) => {
                answers.push(Answer::Failed(e));
                from = at.saturating_add(1);
            }
        }
    }
    Ok(Applied { answers, refreshed })
}

/// The update of a write the writer stopped at. A version conflict's
/// words start with the document's id, so a conflict or a rejection is
/// never one, whatever its id.
fn growth(outcome: &BulkOutcome) -> Option<&str> {
    if outcome.conflict || outcome.retryable {
        return None;
    }
    outcome.failure.as_deref()?.strip_prefix(GROWTH_MARK)
}

/// Whether the writer deferred a write: its words are the mark alone.
fn deferred(outcome: &BulkOutcome) -> bool {
    !outcome.conflict && !outcome.retryable && outcome.failure.as_deref() == Some(DEFERRED_MARK)
}

/// Puts `update`, the writer's text of a write's new fields, through `grow`.
fn put(
    grow: Option<&dyn Grow>,
    shard: &ShardId,
    update: &str,
    until: Instant,
) -> Result<(), RemoteException> {
    let Some(grow) = grow else {
        return Err(refuse::illegal_state(
            "this node cannot put a dynamic mapping update to the cluster manager".to_owned(),
        ));
    };
    let addition = Mapping::parse(update.as_bytes())
        .map_err(|e| refuse::illegal_state(format!("the writer's mapping update: {e:?}")))?;
    grow.grow(&shard.index.name, &shard.index.uuid, &addition, until)
        .map_err(|e| {
            let exception = e.exception();
            oss_obs::warn!(
                "stock dynamic mapping update failed",
                index = shard.index.name.as_str(),
                shard = shard.id,
                reason = exception.message.as_deref().unwrap_or("")
            );
            exception
        })
}

fn borrowed<'a>(op: &'a BulkOperation<'static>) -> BulkOperation<'a> {
    BulkOperation {
        version: None,
        // ALLOC: one id an operation a round.
        id: op.id.clone(),
        source: std::borrow::Cow::Borrowed(op.source.as_ref()),
        deletion: op.deletion,
        if_seq_no: op.if_seq_no,
        if_primary_term: op.if_primary_term,
        require_absent: op.require_absent,
        // ALLOC: as above.
        routing: op.routing.clone(),
    }
}

/// The writer answered each operation sent, in order, by its id: anything
/// else is refused rather than matched to the wrong item.
fn check_outcomes(
    answered: &[BulkOutcome],
    sent: &[BulkOperation<'_>],
) -> Result<(), RemoteException> {
    let ids = answered.iter().map(|o| o.id.as_str());
    if answered.len() != sent.len() || !ids.eq(sent.iter().map(|op| op.id.as_str())) {
        return Err(refuse::illegal_state(format!(
            "the writer answered {} outcomes for {} operations, or out of order",
            answered.len(),
            sent.len()
        )));
    }
    Ok(())
}
