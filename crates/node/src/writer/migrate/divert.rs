//! The target's half of the source guard: the writes a cut-over
//! migration's guard claimed are sent to its target, and the deletes the
//! subset rule asks for: in the target after a write the source kept, in
//! the source after a subset write the target took.

use oss_rest::Exception;
use oss_writer::bulk::{
    Bulk, IdGenerator, IndexInfo, ItemResult, Kind as OpKind, Op, Planned, doc_status,
};
use oss_writer::index::Written;

use super::super::redirect::items_of;
use super::super::{Failure, NOT_OWNER, RoleTarget, WriterRole};
use super::guard::{Guard, Route};

/// `item` as a write to `target`, under the id it was planned with. The
/// source's pipelines already ran on it, so the target's default one does
/// not.
fn retargeted(item: &Planned<'_>, target: &str) -> Op {
    // ALLOC: one copy an item the guard claims, at most the group.
    let mut op = item.op.clone();
    op.action.index = Some(target.to_owned()); // ALLOC: one name an item.
    op.action.id = Some(item.id.to_owned()); // ALLOC: one id an item.
    op.action.pipeline = Some("_none".to_owned()); // ALLOC: as the name.
    op.action.require_alias = false;
    op
}

/// A delete of `item`'s id in `target`.
fn delete_in(item: &Planned<'_>, target: &str) -> Op {
    let mut op = retargeted(item, target);
    op.action.kind = OpKind::Delete;
    op.action.create = false;
    op.action.expect = oss_writer::index::Expect::default();
    op.source = Vec::new();
    op
}

/// The answer of every item of a target bulk that failed whole.
fn failed(n: usize, reason: &str) -> Vec<ItemResult> {
    (0..n)
        .map(|_| ItemResult::Failed {
            status: 503,
            // ALLOC: error path; one message an item.
            error: Exception::new(NOT_OWNER, format!("the migration target refused: {reason}")),
        })
        .collect()
}

impl WriterRole {
    /// Answers `group`'s items of `index` shard `shard` from `outcomes`,
    /// through the index's migration guard when it has one.
    pub(in crate::writer) fn answer(
        &self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        outcomes: Vec<Result<Written, Failure>>,
    ) -> Vec<ItemResult> {
        match self.splits.guards.get(&index.uuid) {
            Some(guard) => self.divert(&guard, index, shard, group, outcomes),
            None => items_of(outcomes, index, shard),
        }
    }

    /// Answers `group`'s items from `outcomes`, first sending those `guard`
    /// claimed to its target, and the deletes the subset rule asks for.
    /// The rule is read without the window: an item `apply_group` routed
    /// while it was open is followed up as it was routed.
    fn divert(
        &self,
        guard: &Guard,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        outcomes: Vec<Result<Written, Failure>>,
    ) -> Vec<ItemResult> {
        // ALLOC: one operation and one place an item, at most the group.
        let mut ops: Vec<Op> = Vec::new();
        let mut places: Vec<(usize, bool)> = Vec::new();
        for (n, (item, outcome)) in group.iter().zip(&outcomes).enumerate() {
            match outcome {
                Err(Failure::Diverted) => {
                    ops.push(retargeted(item, guard.target()));
                    places.push((n, false));
                }
                Ok(_) if guard.rule(&item.op.action, &item.op.source) == Route::SourceAndDelete => {
                    ops.push(delete_in(item, guard.target()));
                    places.push((n, true));
                }
                _ => {}
            }
        }
        let mut answers = items_of(outcomes, index, shard);
        if ops.is_empty() {
            return answers;
        }
        let results = self.write_target(&ops);
        for ((n, follow_up), (status, result)) in places.into_iter().zip(results) {
            let (Some(answer), Some(item)) = (answers.get_mut(n), group.get(n)) else {
                continue;
            };
            if !follow_up && status < 300 && guard.is_subset() {
                // The id may have been the source's, out of the subset
                // until this write: it is the target's now.
                if let Some(failed) = self.delete_in_source(index, shard, item) {
                    *answer = failed;
                    continue;
                }
            }
            let take = !follow_up
                // A delete the target found is the document's real answer.
                || (item.op.action.kind == OpKind::Delete && status == 200)
                // The target kept a copy it must not: the client tries again.
                || (status >= 300 && status != 404);
            if take {
                *answer = result;
            }
        }
        answers
    }

    /// Deletes `item`'s id in the source shard; the answer when that failed.
    fn delete_in_source(
        &self,
        index: &IndexInfo,
        shard: u32,
        item: &Planned<'_>,
    ) -> Option<ItemResult> {
        let op = delete_in(item, &index.name);
        let planned = Planned {
            position: item.position,
            op: &op,
            id: item.id,
        };
        let outcomes = self.group(index, shard, std::slice::from_ref(&planned));
        match outcomes.into_iter().next() {
            Some(Ok(_)) => None,
            other => items_of(other.into_iter().collect(), index, shard).pop(),
        }
    }

    /// Writes `ops` through the node's bulk path: one answer an operation,
    /// with its document status.
    fn write_target(&self, ops: &[Op]) -> Vec<(u16, ItemResult)> {
        let mut ids = IdGenerator::new(0, [0; 6]);
        let mut target = RoleTarget::new(self);
        let mut run = Bulk::new(&mut target, &mut ids, super::super::now_millis(), false);
        let items = run.slice(ops).and_then(|()| run.finish());
        match items {
            Ok(items) => items
                .into_iter()
                .map(|item| (doc_status(&item), item.result))
                .collect(),
            Err(e) => failed(
                ops.len(),
                e.as_exception().map_or("its bulk failed", |x| x.reason()),
            )
            .into_iter()
            .map(|result| (503, result))
            .collect(),
        }
    }
}
