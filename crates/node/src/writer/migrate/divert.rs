//! The writes a cut-over migration's guard routed, carried out as routed:
//! those for the target written there (and, for a subset, their ids deleted
//! in the source, which may have held them out of the subset), then those
//! for the source applied there in one group, unguarded, and their ids
//! deleted in the target. Each step is one bulk or one group.

use oss_rest::Exception;
use oss_writer::bulk::{
    Bulk, IdGenerator, IndexInfo, ItemResult, Kind as OpKind, Op, Planned, doc_status,
};
use oss_writer::index::Written;

use super::super::redirect::items_of;
use super::super::{Failure, NOT_OWNER, RoleTarget, WriterRole};
use super::guard::{Guard, Route, UNGUARDED};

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
    /// carrying out first what the index's migration guard routed.
    pub(in crate::writer) fn answer(
        &self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        outcomes: Vec<Result<Written, Failure>>,
    ) -> Vec<ItemResult> {
        let routed = outcomes
            .iter()
            .any(|o| matches!(o, Err(Failure::Diverted(_))));
        match self.splits.guards.get(&index.uuid).filter(|_| routed) {
            Some(guard) => self.divert(&guard, index, shard, group, outcomes),
            // Not routed, or the guard gone since: a routed item is answered
            // retryable, unapplied.
            None => items_of(outcomes, index, shard),
        }
    }

    fn divert(
        &self,
        guard: &Guard,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        outcomes: Vec<Result<Written, Failure>>,
    ) -> Vec<ItemResult> {
        let route = |n: usize| match outcomes.get(n) {
            Some(Err(Failure::Diverted(r))) => Some(*r),
            _ => None,
        };
        // ALLOC: one place an item routed, at most the group.
        let to_target: Vec<usize> = (0..group.len())
            .filter(|n| route(*n) == Some(Route::Target))
            .collect();
        let kept: Vec<usize> = (0..group.len())
            .filter(|n| route(*n) == Some(Route::SourceAndDelete))
            .collect();
        let mut answers = items_of(outcomes, index, shard);
        // 1. The target's writes.
        // ALLOC: one operation an item routed, at most the group.
        let ops: Vec<Op> = to_target
            .iter()
            .filter_map(|n| group.get(*n))
            .map(|item| retargeted(item, guard.target()))
            .collect();
        // 2. The source's: the writes it keeps, and the ids the target took
        // from a subset.
        // ALLOC: one operation a source write, at most twice the group.
        let mut source_ops: Vec<(usize, Op, bool)> = Vec::new();
        for (n, (status, result)) in to_target.iter().zip(self.write_target(&ops)) {
            if let Some(answer) = answers.get_mut(*n) {
                *answer = result;
            }
            if let Some(item) = group.get(*n).filter(|_| status < 300 && guard.is_subset()) {
                source_ops.push((*n, delete_in(item, &index.name), false));
            }
        }
        for n in &kept {
            if let Some(item) = group.get(*n) {
                source_ops.push((*n, item.op.clone(), true));
            }
        }
        // ALLOC: one item a source write.
        let planned: Vec<Planned<'_>> = source_ops
            .iter()
            .filter_map(|(n, op, _)| {
                group.get(*n).map(|item| Planned {
                    position: UNGUARDED,
                    op,
                    id: item.id,
                })
            })
            .collect();
        let applied = if planned.is_empty() {
            Vec::new()
        } else {
            self.group(index, shard, &planned)
        };
        // ALLOC: one place a write the source kept, at most the group.
        let mut deletes: Vec<usize> = Vec::new();
        for ((n, _, is_kept), outcome) in source_ops.iter().zip(applied) {
            let ok = outcome.is_ok();
            if *is_kept && ok {
                deletes.push(*n);
            }
            // A write the source kept is answered by the source; an id the
            // source failed to let go of fails the write, to be tried again.
            if (*is_kept || !ok)
                && let (Some(answer), Some(result)) = (
                    answers.get_mut(*n),
                    items_of(vec![outcome], index, shard).pop(),
                )
            {
                *answer = result;
            }
        }
        // 3. The target lets go of the ids the source kept.
        // ALLOC: one operation a delete, at most the group.
        let ops: Vec<Op> = deletes
            .iter()
            .filter_map(|n| group.get(*n))
            .map(|item| delete_in(item, guard.target()))
            .collect();
        for (n, (status, result)) in deletes.iter().zip(self.write_target(&ops)) {
            let (Some(answer), Some(item)) = (answers.get_mut(*n), group.get(*n)) else {
                continue;
            };
            // A delete the target found is the document's real answer; a
            // copy the target kept fails the write, to be tried again.
            if (item.op.action.kind == OpKind::Delete && status == 200)
                || (status >= 300 && status != 404)
            {
                *answer = result;
            }
        }
        answers
    }

    /// Writes `ops` through the node's bulk path: one answer an operation,
    /// with its document status.
    fn write_target(&self, ops: &[Op]) -> Vec<(u16, ItemResult)> {
        if ops.is_empty() {
            return Vec::new();
        }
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
