//! The source guard (ADR 0220 items 7 and 8): once a migration's cutover
//! moved the aliases, writes still reaching the source go where the subset
//! rule sends them, for the alias propagation window.
//!
//! - every write of a whole-index migration goes to the target;
//! - an index or create whose source matches the subset goes to the target,
//!   and its id is deleted in the source (it may have been the source's);
//! - any other index, and every delete, applies to the source, and the
//!   document is deleted in the target (it is not, or no longer, in the
//!   subset);
//! - a write conditional on the source's sequence numbers (`if_seq_no`, as
//!   a bulk `update` resolves to), and a partial update, are refused
//!   retryable: the source's copy may be stale, so the client reads the
//!   document again through the alias, now the target.
//!
//! The writes held by the fence take this path too, as the guard is set
//! before the hold is let go. Each write is routed once, under the shard's
//! lock, and answered as routed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use oss_doc::mapping::json::parse;
use oss_writer::bulk::{Action, Kind as OpKind};
use oss_writer::index::UNASSIGNED_SEQ_NO;

use super::super::lock;
use super::subset::{Kind, Subset};

/// How long past its window a guard is still found, so a group the guard
/// routed still has its follow-up writes sent once the window closed.
const GRACE: Duration = Duration::from_secs(60);

/// The position of an item the guard already routed, applied to the source
/// as routed: the guard leaves it be.
pub(in crate::writer) const UNGUARDED: usize = usize::MAX;

/// Where the guard sends one write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// To the source alone: the guard's window is not open.
    Source,
    /// To the target; a subset migration also deletes the id in the source.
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
    /// When the cutover started the window; unset before it.
    since: OnceLock<Instant>,
    window: Duration,
}

impl Guard {
    /// A guard sending writes to `target` by `subset` (none: every write)
    /// over the target's field `kinds`, for `window` from its start.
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
            since: OnceLock::new(),
            window,
        }
    }

    /// Opens the window now, unless it was opened already.
    pub fn start(&self) {
        self.since.get_or_init(Instant::now);
    }

    /// The target index's name.
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Whether the migration copies a subset rather than the whole index.
    pub fn is_subset(&self) -> bool {
        self.subset.is_some()
    }

    /// Whether the window is open.
    pub fn live(&self) -> bool {
        self.within(Duration::ZERO)
    }

    fn within(&self, past: Duration) -> bool {
        self.since
            .get()
            .is_some_and(|since| since.elapsed() < self.window.saturating_add(past))
    }

    /// Where a write of `action` with `source` goes now.
    pub fn route(&self, action: &Action, source: &[u8]) -> Route {
        if self.live() {
            self.rule(action, source)
        } else {
            Route::Source
        }
    }

    /// Where the subset rule sends a write of `action` with `source`,
    /// window aside.
    pub fn rule(&self, action: &Action, source: &[u8]) -> Route {
        if action.kind == OpKind::Update || action.expect.if_seq_no != UNASSIGNED_SEQ_NO {
            return Route::Refuse;
        }
        let in_subset = match (&self.subset, action.kind) {
            (None, _) => true,
            (Some(_), OpKind::Delete | OpKind::Update) => false,
            // ALLOC: one parsed document a write the guard routes, bounded
            // by the bulk's source bytes, for the guard's window only.
            (Some(subset), OpKind::Index | OpKind::Create) => {
                parse(source).is_ok_and(|doc| subset.matches(&doc, &|f| self.kinds.get(f).cloned()))
            }
        };
        if in_subset {
            Route::Target
        } else {
            Route::SourceAndDelete
        }
    }
}

/// The indices this node migrates or guards, by index uuid.
#[derive(Default)]
pub(in crate::writer) struct Guards {
    by_index: Mutex<HashMap<String, Arc<Guard>>>,
    /// Whether a guard is set here: while none is, a write takes no lock
    /// to find out.
    any: AtomicBool,
    /// The migrations copying each index here: its shards stay open.
    migrating: Arc<Mutex<HashMap<String, usize>>>,
    /// The targets' seals, read before a migration bulk is applied.
    pub(in crate::writer) seals: super::seal::Seals,
    /// The slots moving away frozen, read before any group is applied.
    pub(in crate::writer) frozen: super::moving::Frozen,
}

/// One migration of an index counted as running until dropped.
#[derive(Debug)]
pub struct Migrating {
    migrating: Arc<Mutex<HashMap<String, usize>>>,
    uuid: String,
}

impl Drop for Migrating {
    fn drop(&mut self) {
        let mut migrating = lock(&self.migrating);
        if let Some(n) = migrating.get_mut(&self.uuid) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                migrating.remove(&self.uuid);
            }
        }
    }
}

impl Guards {
    /// Starts `guard`'s window and guards index `uuid` with it; ended
    /// guards go first.
    pub(in crate::writer) fn add(&self, uuid: &str, guard: Arc<Guard>) {
        guard.start();
        let mut by_index = lock(&self.by_index);
        by_index.retain(|_, g| g.within(GRACE));
        // ALLOC: one entry a migration cut over here, for its window.
        by_index.insert(uuid.to_owned(), guard);
        self.any.store(true, Ordering::Release);
    }

    /// The guard of index `uuid`, until a grace past its window.
    pub(in crate::writer) fn get(&self, uuid: &str) -> Option<Arc<Guard>> {
        if !self.any.load(Ordering::Acquire) {
            return None;
        }
        let mut by_index = lock(&self.by_index);
        by_index.retain(|_, g| g.within(GRACE));
        if by_index.is_empty() {
            self.any.store(false, Ordering::Release);
            return None;
        }
        by_index.get(uuid).cloned()
    }

    /// Counts a migration of index `uuid` as running until the answer drops.
    pub(in crate::writer) fn migrating(&self, uuid: &str) -> Migrating {
        // ALLOC: one entry an index migrating here.
        let mut migrating = lock(&self.migrating);
        let n = migrating.entry(uuid.to_owned()).or_default();
        *n = n.saturating_add(1);
        drop(migrating);
        Migrating {
            migrating: Arc::clone(&self.migrating),
            uuid: uuid.to_owned(), // ALLOC: as the entry.
        }
    }

    /// Whether index `uuid` is migrating or guarded here: its shards stay
    /// open, unmoved.
    pub(in crate::writer) fn holds(&self, uuid: &str) -> bool {
        self.get(uuid).is_some_and(|g| g.live()) || lock(&self.migrating).contains_key(uuid)
    }
}

#[cfg(test)]
#[path = "guard_tests.rs"]
mod tests;
