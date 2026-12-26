//! The source guard (ADR 0220 items 7 and 8): once a migration's cutover
//! moved the aliases, writes still reaching the source go where the subset
//! rule sends them, for the alias propagation window.
//!
//! - every write of a whole-index migration goes to the target;
//! - an index or create whose source matches the subset goes to the target;
//! - any other index, and every delete, applies to the source, and the
//!   document is deleted in the target (it is not, or no longer, in the
//!   subset);
//! - a write the target would take that is conditional on the source's
//!   sequence numbers (`if_seq_no`, as a bulk `update` resolves to), and a
//!   partial update, are refused retryable: the client reads the document
//!   again through the alias, now the target.
//!
//! The writes held by the fence take this path too, as the guard is set
//! before the hold is let go.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_doc::mapping::json::parse;
use oss_writer::bulk::{Action, Kind as OpKind};
use oss_writer::index::UNASSIGNED_SEQ_NO;

use super::super::lock;
use super::subset::{Kind, Subset};

/// Where the guard sends one write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// To the source alone: the guard's window ended.
    Source,
    /// To the target alone.
    Target,
    /// To the source, and a delete of its id to the target.
    SourceAndDelete,
    /// Refused, retryable.
    Refuse,
}

/// One cut-over migration's guard on its source.
#[derive(Debug)]
pub struct Guard {
    target: String,
    subset: Option<Subset>,
    kinds: HashMap<String, Kind>,
    since: Instant,
    window: Duration,
}

impl Guard {
    /// A guard sending writes to `target` by `subset` (none: every write)
    /// over the target's field `kinds`, for `window` from now.
    pub fn new(
        target: &str,
        subset: Option<Subset>,
        kinds: HashMap<String, Kind>,
        window: Duration,
    ) -> Self {
        Self {
            target: target.to_owned(), // ALLOC: one name a migration.
            subset,
            kinds,
            since: Instant::now(),
            window,
        }
    }

    /// The target index's name.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Whether the window is still open.
    pub fn live(&self) -> bool {
        self.since.elapsed() < self.window
    }

    /// Where a write of `action` with `source` goes.
    pub fn route(&self, action: &Action, source: &[u8]) -> Route {
        if !self.live() {
            return Route::Source;
        }
        let to_target = match (&self.subset, action.kind) {
            (_, OpKind::Update) => return Route::Refuse,
            (None, _) => true,
            (Some(_), OpKind::Delete) => false,
            (Some(subset), OpKind::Index | OpKind::Create) => {
                parse(source).is_ok_and(|doc| subset.matches(&doc, &|f| self.kinds.get(f).cloned()))
            }
        };
        match (to_target, action.expect.if_seq_no != UNASSIGNED_SEQ_NO) {
            (true, true) => Route::Refuse,
            (true, false) => Route::Target,
            (false, _) => Route::SourceAndDelete,
        }
    }
}

/// The guards of this node's sources, by index uuid.
#[derive(Default)]
pub(in crate::writer) struct Guards {
    by_index: Mutex<HashMap<String, Arc<Guard>>>,
    /// Whether a guard was ever set here: until one was, a write takes no
    /// lock to find out.
    any: AtomicBool,
}

impl Guards {
    /// Guards index `uuid` with `guard`; ended guards go first.
    pub(in crate::writer) fn add(&self, uuid: &str, guard: Arc<Guard>) {
        let mut by_index = lock(&self.by_index);
        by_index.retain(|_, g| g.live());
        // ALLOC: one entry a migration cut over here, for its window.
        by_index.insert(uuid.to_owned(), guard);
        self.any.store(true, Ordering::Release);
    }

    /// The live guard of index `uuid`.
    pub(in crate::writer) fn get(&self, uuid: &str) -> Option<Arc<Guard>> {
        if !self.any.load(Ordering::Acquire) {
            return None;
        }
        let by_index = lock(&self.by_index);
        by_index.get(uuid).filter(|g| g.live()).cloned()
    }

    /// Whether index `uuid` is guarded now: its shards stay open here.
    pub(in crate::writer) fn holds(&self, uuid: &str) -> bool {
        self.get(uuid).is_some()
    }
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;
