//! A reindex run as several walks at once: each worker takes the next
//! source shard from a shared queue, copies it, and takes another.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use oss_coordinator::docs::by_query::{Source, Walk, walk_observed};
use oss_rest::RestError;
use oss_writer::bulk::IdGenerator;

use super::now_millis;
use super::reindex::ReindexChange;
use super::reindex_settings::ReindexSettings;
use super::tasks::Progress;
use crate::update_body::ScriptDef;
use crate::writer::WriterRole;
use oss_writer::bulk::IndexInfo;

/// How often the run looks at the task's cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(50);

/// What a reindex needs besides its source, which every worker shares.
pub(super) struct Run<'a, S: Source<Error = RestError> + Sync> {
    pub source: &'a S,
    /// The queue of source shards.
    pub shards: &'a [u32],
    /// `refresh` and `conflicts=abort`.
    pub flags: (bool, bool),
    /// What each worker's change copies with.
    pub role: &'a WriterRole,
    pub infos: (&'a IndexInfo, &'a IndexInfo),
    pub create: bool,
    pub script: Option<&'a ScriptDef>,
    pub settings: ReindexSettings,
    /// The node address its ids carry.
    pub address: [u8; 6],
    /// The task's own cancel flag.
    pub cancel: &'a AtomicBool,
    pub progress: &'a Progress,
}

/// The sum of what the workers did.
pub(super) struct Done {
    pub walk: Walk,
    /// `(created, updated, deleted)`.
    pub counts: (u64, u64, u64),
    pub retries: u64,
}

/// What one worker has done so far: its walk and how its changes split.
type Seen = (Walk, (u64, u64, u64));

/// One worker's tally.
struct Part {
    walk: Walk,
    counts: (u64, u64, u64),
    retries: u64,
    error: Option<RestError>,
}

fn add3(a: (u64, u64, u64), b: (u64, u64, u64)) -> (u64, u64, u64) {
    (
        a.0.saturating_add(b.0),
        a.1.saturating_add(b.1),
        a.2.saturating_add(b.2),
    )
}

impl<S: Source<Error = RestError> + Sync> Run<'_, S> {
    /// Runs `workers` walks at once to the end, to a failure, or to a
    /// cancel. A failure or a conflict abort stops the others at their next
    /// page.
    pub(super) fn run(&self, workers: usize) -> Result<Done, RestError> {
        // The workers' own stop flag: set by a cancel or by a failing
        // worker, so a failure is not reported as a user's cancel.
        let stop = AtomicBool::new(false);
        let next = AtomicUsize::new(0);
        // ALLOC: one slot a worker, at most `max_slices`.
        let seen = Mutex::new(vec![(Walk::empty(), (0, 0, 0)); workers]);
        let parts: Vec<Part> = std::thread::scope(|scope| {
            // ALLOC: one handle a worker.
            let handles: Vec<_> = (0..workers)
                .map(|i| {
                    let (stop, next, seen) = (&stop, &next, &seen);
                    scope.spawn(move || self.worker(i, stop, next, seen))
                })
                .collect();
            while handles.iter().any(|h| !h.is_finished()) {
                if self.cancel.load(Ordering::Relaxed) {
                    stop.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(CANCEL_POLL);
            }
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| Part {
                        walk: Walk::empty(),
                        counts: (0, 0, 0),
                        retries: 0,
                        error: Some(RestError::simple(500, "a reindex slice panicked")),
                    })
                })
                .collect()
        });
        let mut done = Done {
            walk: Walk::empty(),
            counts: (0, 0, 0),
            retries: 0,
        };
        let mut first_error = None;
        for part in parts {
            if first_error.is_none() {
                first_error = part.error;
            }
            done.walk.absorb(&part.walk);
            done.counts = add3(done.counts, part.counts);
            done.retries = done.retries.saturating_add(part.retries);
        }
        first_error.map_or(Ok(done), Err)
    }

    fn worker(
        &self,
        index: usize,
        stop: &AtomicBool,
        next: &AtomicUsize,
        seen: &Mutex<Vec<Seen>>,
    ) -> Part {
        let seed = u32::try_from(index).unwrap_or(0);
        let mut ids = IdGenerator::new(seed, self.address);
        let mut change = ReindexChange::new(
            self.role,
            self.infos,
            self.create,
            self.script,
            &mut ids,
            now_millis(),
            (self.settings, stop),
        );
        let mut part = Part {
            walk: Walk::empty(),
            counts: (0, 0, 0),
            retries: 0,
            error: None,
        };
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(&shard) = self.shards.get(at) else {
                break;
            };
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let before = part.walk.clone();
            let result = walk_observed(
                self.source,
                &[shard],
                (u64::MAX, self.flags.0, self.flags.1),
                &mut change,
                &mut |now, split| {
                    let mut sum = before.clone();
                    sum.absorb(now);
                    let mut all = seen.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(slot) = all.get_mut(index) {
                        // The change's split is its running total over the shards so far.
                        *slot = (sum, split);
                    }
                    let mut walk = Walk::empty();
                    let mut split = (0, 0, 0);
                    for (w, s) in all.iter() {
                        walk.absorb(w);
                        split = add3(split, *s);
                    }
                    self.progress.set(&walk, split);
                },
            );
            match result {
                Ok(walk) => {
                    let aborted = walk.aborted_on.is_some();
                    part.walk.absorb(&walk);
                    if aborted {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
                Err(e) => {
                    part.error = Some(e);
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
        part.counts = (change.created, change.updated, change.deleted);
        part.retries = change.retries;
        part
    }
}
