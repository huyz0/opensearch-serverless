//! The change a reindex makes: each hit is read from the source index, run
//! through the script if there is one, and written to the destination.

use oss_coordinator::docs::by_query::{Applied, Change, Hit};
use oss_coordinator::docs::update::ScriptOp;
use oss_coordinator::docs::update_script::run_update;
use oss_rest::{Exception, RestError};
use oss_writer::bulk::{
    Action, Bulk, IdGenerator, IndexInfo, Item, ItemResult, Kind, Op, doc_status,
};
use oss_writer::index::{Expect, MATCH_ANY, VersionType};

use super::reindex_settings::{BULK_BYTES, ReindexSettings};
use crate::update_body::ScriptDef;
use crate::writer::{RoleTarget, WriterRole};

/// Copies hits of `source` into `dest` through the `_bulk` machinery.
pub(crate) struct ReindexChange<'a> {
    role: &'a WriterRole,
    source: &'a IndexInfo,
    dest: &'a IndexInfo,
    create: bool,
    script: Option<&'a ScriptDef>,
    ids: &'a mut IdGenerator,
    now_millis: u64,
    settings: ReindexSettings,
    cancel: &'a std::sync::atomic::AtomicBool,
    /// Times a bulk's refused items were sent again.
    pub(crate) retries: u64,
    /// Documents written to the destination that were not there.
    pub(crate) created: u64,
    /// Destination documents overwritten.
    pub(crate) updated: u64,
    /// Destination documents the script deleted.
    pub(crate) deleted: u64,
}

impl<'a> ReindexChange<'a> {
    /// Copies `source` into `dest` on `role`, through `script` when given,
    /// stamped `now_millis`; `create` makes an existing document a conflict.
    pub(crate) fn new(
        role: &'a WriterRole,
        (source, dest): (&'a IndexInfo, &'a IndexInfo),
        create: bool,
        script: Option<&'a ScriptDef>,
        ids: &'a mut IdGenerator,
        now_millis: u64,
        (settings, cancel): (ReindexSettings, &'a std::sync::atomic::AtomicBool),
    ) -> Self {
        Self {
            role,
            source,
            dest,
            create,
            script,
            ids,
            now_millis,
            settings,
            cancel,
            retries: 0,
            created: 0,
            updated: 0,
            deleted: 0,
        }
    }
}

/// What one hit becomes before it is written.
enum Prepared {
    /// Nothing to write: the hit's answer.
    Skip(Applied),
    /// An operation to write, a delete or an index.
    Write(Op, Kind),
}

impl ReindexChange<'_> {
    /// Reads `hit` from the source, runs the script, and says what to write.
    fn prepare(&self, hit: &Hit) -> Result<Prepared, RestError> {
        let shard = crate::get_route::shard_of(self.source, &hit.id, None)?;
        let found = self
            .role
            .get_owned(self.source, shard, &hit.id, true)
            .map_err(|reason| {
                RestError::exception(
                    503,
                    Exception::new("no_shard_available_action_exception", reason),
                )
            })?;
        // The document was deleted after the search: nothing to copy.
        let Some(found) = found else {
            return Ok(Prepared::Skip(Applied::Noop));
        };
        let dest = self.dest.name.to_string(); // ALLOC: one name a hit, bounded by the page.
        let (kind, source) = match self.script {
            None => (Kind::Index, found.source),
            Some(script) => {
                let out = run_update(
                    &script.source,
                    &script.params,
                    true,
                    &dest,
                    &hit.id,
                    found.version,
                    &found.source,
                )
                .map_err(|reason| {
                    RestError::exception(
                        400,
                        // ALLOC: error path; one message.
                        Exception::new("script_exception", reason),
                    )
                })?;
                match out.op {
                    ScriptOp::Index | ScriptOp::Create => (Kind::Index, out.source),
                    ScriptOp::Delete => (Kind::Delete, Vec::new()),
                    ScriptOp::Noop => return Ok(Prepared::Skip(Applied::Noop)),
                }
            }
        };
        let action = Action {
            kind,
            index: Some(dest),
            id: Some(hit.id.clone()), // ALLOC: one id a hit, bounded by the page.
            routing: None,
            create: self.create && kind == Kind::Index,
            expect: Expect {
                version: MATCH_ANY,
                version_type: VersionType::Internal,
                if_seq_no: oss_writer::index::UNASSIGNED_SEQ_NO,
                if_primary_term: 0,
            },
            pipeline: None,
            require_alias: false,
            migration: None,
        };
        Ok(Prepared::Write(Op { action, source }, kind))
    }

    /// Writes `ops` in one bulk, and again the items the node refused with a
    /// 429 up to the retry limit, each wait twice the last; `refresh` on every
    /// pass that writes. An item still refused after the last retry keeps its
    /// 429; one refused when the task is cancelled stays refused too.
    fn write(&mut self, ops: &[Op], refresh: bool) -> Result<Vec<Item>, RestError> {
        // ALLOC: one slot an operation of the bulk, at most `bulk_docs`.
        let mut done: Vec<Option<Item>> = ops.iter().map(|_| None).collect();
        let mut pending: Vec<usize> = (0..ops.len()).collect();
        let mut attempt = 0u32;
        loop {
            // ALLOC: one copy an operation still pending.
            let sending: Vec<Op> = pending
                .iter()
                .filter_map(|n| ops.get(*n).cloned())
                .collect();
            let mut target = RoleTarget::new(self.role);
            let mut run = Bulk::new(&mut target, self.ids, self.now_millis, refresh);
            run.slice(&sending)?;
            let items = run.finish()?;
            let mut again = Vec::new();
            for (n, item) in pending.iter().zip(items) {
                let refused = doc_status(&item) == 429;
                if refused && attempt < self.settings.max_retries {
                    again.push(*n);
                } else if let Some(slot) = done.get_mut(*n) {
                    *slot = Some(item);
                }
            }
            if again.is_empty() {
                break;
            }
            attempt = attempt.saturating_add(1);
            self.retries = self.retries.saturating_add(1);
            if !self.back_off(self.settings.wait_millis(attempt)) {
                // Cancelled while waiting: what was refused stays refused.
                break;
            }
            pending = again;
        }
        done.into_iter()
            .map(|item| {
                item.ok_or_else(|| RestError::simple(500, "the reindex write produced no result"))
            })
            .collect()
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Waits `millis`, in short steps so a cancel ends it; false when the
    /// task was cancelled.
    fn back_off(&self, millis: u64) -> bool {
        let mut left = millis;
        while left > 0 {
            if self.cancelled() {
                return false;
            }
            let step = left.min(100);
            std::thread::sleep(std::time::Duration::from_millis(step));
            left = left.saturating_sub(step);
        }
        true
    }

    /// What the write of an item says about its hit, counted.
    fn tally(&mut self, kind: Kind, item: &Item) -> Result<Applied, RestError> {
        match (&item.result, doc_status(item)) {
            (ItemResult::Written { .. }, 201) => {
                self.created = self.created.saturating_add(1);
                Ok(Applied::Changed)
            }
            (ItemResult::Written { .. }, _) if kind == Kind::Delete => {
                self.deleted = self.deleted.saturating_add(1);
                Ok(Applied::Changed)
            }
            (ItemResult::Written { .. }, _) => {
                self.updated = self.updated.saturating_add(1);
                Ok(Applied::Changed)
            }
            (ItemResult::Failed { error, .. }, 409) => {
                Ok(Applied::Conflict(error.reason().to_owned())) // ALLOC: error path; one message.
            }
            // Only a bulk `update` item is a no-op; a reindex writes index or delete
            // items, so "wrote nothing" is read as that.
            (ItemResult::Noop { .. }, _) => Ok(Applied::Noop),
            (ItemResult::Failed { status, error }, _) => Err(RestError::simple(
                *status,
                // ALLOC: error path; one message.
                format!("[{}] {}", error.kind(), error.reason()),
            )),
        }
    }

    /// Writes what `chunk` holds, in order, and answers for each hit.
    fn flush(
        &mut self,
        chunk: &mut Vec<Prepared>,
        refresh: bool,
        out: &mut Vec<Applied>,
    ) -> Result<(), RestError> {
        // What each hit is, in order: its answer already, or the kind of the
        // operation whose item comes next.
        let mut plan: Vec<Result<Applied, Kind>> = Vec::with_capacity(chunk.len()); // ALLOC: one entry a hit of the chunk.
        let mut ops: Vec<Op> = Vec::new(); // ALLOC: the chunk's operations, moved not copied.
        for p in chunk.drain(..) {
            match p {
                Prepared::Skip(applied) => plan.push(Ok(applied)),
                Prepared::Write(op, kind) => {
                    ops.push(op);
                    plan.push(Err(kind));
                }
            }
        }
        let items = if ops.is_empty() {
            Vec::new()
        } else {
            self.write(&ops, refresh)?
        };
        let mut items = items.into_iter();
        for step in plan {
            match step {
                Ok(applied) => out.push(applied),
                Err(kind) => {
                    let item = items.next().ok_or_else(|| {
                        RestError::simple(500, "the reindex write produced no result")
                    })?;
                    // Refused and the task cancelled while waiting to try
                    // again: the walk ends here, the item is not counted.
                    if doc_status(&item) == 429 && self.cancelled() {
                        break;
                    }
                    out.push(self.tally(kind, &item)?);
                }
            }
        }
        Ok(())
    }
}

impl Change for ReindexChange<'_> {
    type Error = RestError;

    fn split(&self, _: u64) -> (u64, u64, u64) {
        (self.updated, self.created, self.deleted)
    }

    fn takes_pages(&self) -> bool {
        self.settings.bulk_docs > 1
    }

    fn apply(&mut self, hit: &Hit, refresh: bool) -> Result<Applied, RestError> {
        let mut out = Vec::with_capacity(1); // ALLOC: one answer.
        let mut chunk = vec![self.prepare(hit)?]; // ALLOC: one hit.
        self.flush(&mut chunk, refresh, &mut out)?;
        out.pop()
            .ok_or_else(|| RestError::simple(500, "the reindex write produced no result"))
    }

    fn apply_page(
        &mut self,
        hits: &[Hit],
        refresh: bool,
        stop_on_conflict: bool,
    ) -> Result<Vec<Applied>, RestError> {
        // ALLOC: one answer a hit of the page, at most the walk's page.
        let mut out = Vec::with_capacity(hits.len());
        let mut chunk: Vec<Prepared> = Vec::new(); // ALLOC: at most `bulk_docs` hits.
        let mut bytes = 0usize;
        for (i, hit) in hits.iter().enumerate() {
            let prepared = self.prepare(hit)?;
            if let Prepared::Write(op, _) = &prepared {
                bytes = bytes.saturating_add(op.bytes());
            }
            chunk.push(prepared);
            let last = i.saturating_add(1) == hits.len();
            if chunk.len() >= self.settings.bulk_docs || bytes >= BULK_BYTES || last {
                self.flush(&mut chunk, refresh && last, &mut out)?;
                bytes = 0;
                if self.cancelled()
                    || (stop_on_conflict && out.iter().any(|a| matches!(a, Applied::Conflict(_))))
                {
                    break;
                }
            }
        }
        Ok(out)
    }
}
