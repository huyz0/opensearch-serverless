//! A copy's merges, run without its lock: a merge a refresh made due is
//! taken holding the copy, run on a thread of its own with the copy let
//! go, and published holding it again, so bulks, refreshes and searches
//! go on meanwhile; the copy's next write commits it. The merge gate bounds the threads: a merge is only taken
//! with its guard. Whatever replaces or shuts the copy's engine ends the
//! merge first, holding the copy: it aborts the run, waits for it, and
//! deletes what it wrote before another writer could reuse its name
//! ([spec](../../../../../docs/specs/stock-copy-merges/SPEC.md)).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(test)]
use std::sync::mpsc::{Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use lucene_index::index_writer::MergeAbort;
use lucene_store::FsDirectory;
use oss_stock_engine::engine::{RanShardMerge, ShardMerge};

use super::shards::lock;
use super::slot::Slot;

/// Numbers merges across copies, so a merge's thread finds its own.
static NEXT_MERGE: AtomicU64 = AtomicU64::new(1);

/// A copy's merge in flight, and the copy it publishes into.
#[derive(Default)]
pub(crate) struct Merges {
    /// The copy, set once it is shared; none, no merge is taken.
    me: OnceLock<Weak<Mutex<Slot>>>,
    state: Mutex<Option<Running>>,
    ran: Condvar,
    /// Merges published so far.
    pub(super) published: AtomicU64,
    /// Holds the next merge before it runs, for a test.
    #[cfg(test)]
    pub(super) pause: Mutex<Option<(SyncSender<()>, Receiver<()>)>>,
}

struct Running {
    id: u64,
    abort: MergeAbort,
    phase: Phase,
}

enum Phase {
    Running,
    /// The run ended: what it wrote waits for the publish.
    Ran(Box<RanShardMerge>),
    /// The run's thread unwound outside the merge; nothing to publish.
    Lost,
}

impl Merges {
    fn state(&self) -> MutexGuard<'_, Option<Running>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Names the copy merges publish into, once it is shared.
    pub(super) fn adopt(&self, slot: &Arc<Mutex<Slot>>) {
        let _ = self.me.set(Arc::downgrade(slot));
    }

    /// Whether a merge is in flight.
    pub(super) fn running(&self) -> bool {
        self.state().is_some()
    }

    /// Records how the run `id` ended and wakes whoever waits for it.
    fn ended(&self, id: u64, phase: Phase) {
        let mut state = self.state();
        if let Some(running) = state.as_mut().filter(|r| r.id == id) {
            running.phase = phase;
        }
        drop(state);
        self.ran.notify_all();
    }

    /// Takes the result of the run `id`, once it ended; `None` when it is
    /// not the merge in flight (ended by the copy meanwhile).
    fn take(&self, id: u64) -> Option<Phase> {
        let mut state = self.state();
        if state.as_ref().is_some_and(|r| r.id == id) {
            state.take().map(|r| r.phase)
        } else {
            None
        }
    }

    /// Aborts the merge in flight and waits for its run to end; what it
    /// wrote, to discard.
    fn stop(&self) -> Option<Phase> {
        let mut state = self.state();
        let running = state.as_ref()?;
        running.abort.abort();
        while matches!(state.as_ref().map(|r| &r.phase), Some(Phase::Running)) {
            state = self.ran.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
        state.take().map(|r| r.phase)
    }
}

impl Slot {
    /// Takes the merge a refresh made due and starts its thread; called
    /// holding the copy after each use of its engine.
    pub(super) fn start_due_merge(&mut self) {
        // One check under the copy's lock on the common path: a merge in
        // flight is not due either.
        if self.engine(|engine| engine.merge_due()) != Some(true) || self.merges.running() {
            return;
        }
        let (Some(me), Some(dir)) = (self.merges.me.get().cloned(), self.directory()) else {
            return;
        };
        let merge = match self.engine(|engine| engine.take_merge()) {
            Some(Ok(Some(merge))) => merge,
            Some(Err(reason)) => {
                oss_obs::warn!(
                    "a stock copy's merge could not be taken",
                    allocation_id = self.allocation_id.as_str(),
                    reason = reason.as_str()
                );
                return;
            }
            _ => return,
        };
        let id = NEXT_MERGE.fetch_add(1, Ordering::Relaxed);
        *self.merges.state() = Some(Running {
            id,
            abort: merge.abort_handle(),
            phase: Phase::Running,
        });
        let merges = Arc::clone(&self.merges);
        let allocation_id = self.allocation_id.clone();
        // ALLOC: a thread and its name per merge taken; the merge gate
        // bounds merges in flight.
        let spawned = std::thread::Builder::new()
            .name("stock-merge".to_owned())
            .spawn(move || run(merge, (&dir, &merges, &me), id, &allocation_id));
        if spawned.is_err() {
            // No thread: the merge never ran and wrote nothing.
            *self.merges.state() = None;
            self.engine(|engine| engine.cancel_merge());
        }
    }

    /// Ends the merge in flight before the engine is replaced or shut:
    /// aborts it, waits for its run, and deletes what it wrote while no
    /// other writer can have reused its segment's name.
    pub(super) fn end_merge(&mut self) {
        let Some(phase) = self.merges.stop() else {
            return;
        };
        self.engine(|engine| engine.cancel_merge());
        if let (Phase::Ran(ran), Some(dir)) = (phase, self.directory()) {
            ran.discard(dir.as_ref());
        }
    }
}

/// The merge's thread: runs it without the copy, then publishes it holding
/// the copy, unless the copy ended it meanwhile.
fn run(
    merge: ShardMerge,
    (dir, merges, me): (&FsDirectory, &Merges, &Weak<Mutex<Slot>>),
    id: u64,
    allocation_id: &str,
) {
    let phase = match catch_unwind(AssertUnwindSafe(|| {
        #[cfg(test)]
        {
            let pause = merges.pause.lock().unwrap().take();
            if let Some((started, go)) = pause {
                started.send(()).unwrap();
                go.recv().unwrap();
            }
        }
        merge.run(dir)
    })) {
        // ALLOC: one result per merge run, off the request path.
        Ok(ran) => Phase::Ran(Box::new(ran)),
        Err(_) => Phase::Lost,
    };
    merges.ended(id, phase);
    // A copy dropped ended its merge first.
    let Some(slot) = me.upgrade() else {
        return;
    };
    let mut held = lock(&slot);
    match merges.take(id) {
        Some(Phase::Ran(ran)) => {
            let mut ran = Some(*ran);
            match held.engine(|engine| ran.take().map(|ran| engine.publish_merge(ran))) {
                Some(Some(Ok(true))) => {
                    merges.published.fetch_add(1, Ordering::Relaxed);
                    // The next merge a full tier wants starts now, so a
                    // backlog drains while the copy is written, not later
                    // beside searches. The copy's next write commits this
                    // one (`LocalShard::commit_merged`).
                    held.start_due_merge();
                }
                Some(Some(Err(reason))) => oss_obs::warn!(
                    "a stock copy's merge could not be published",
                    allocation_id = allocation_id,
                    reason = reason.as_str()
                ),
                _ => {}
            }
            // No engine to publish into: delete what the run wrote.
            if let Some(ran) = ran {
                ran.discard(dir);
            }
        }
        Some(Phase::Lost) => {
            oss_obs::warn!(
                "a stock copy's merge panicked; its segments stay as they were",
                allocation_id = allocation_id
            );
            held.engine(|engine| engine.cancel_merge());
        }
        Some(Phase::Running) | None => {}
    }
}
