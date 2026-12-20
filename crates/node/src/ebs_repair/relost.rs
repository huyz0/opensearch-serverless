//! Copies this node lost at its start (docs/specs/ebs-accept, EA-vi
//! design): a restarted process's reconcile drops the record lines of
//! shards it no longer holds (a disk swapped, a damaged log moved away, a
//! directory lost). The node is not lost, so no repair walk runs for it;
//! each dropped line of an index on node disks is copied up again on live
//! holders through the repair's gates, on a thread of its own, until its
//! commit is kept or its index is gone. Hybrid lines need nothing: the
//! object store keeps every commit, and the next publish asks again. The
//! lines wait in a [`RelostFile`] on the node's disk, written before the
//! record drops them, so a process that stops first finds them again.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use super::relost_file::RelostFile;
use super::walk::{Copied, ShardCopy};

/// The most shards one tick copies up: each may take the repair's budget.
const PER_TICK: usize = 2;

/// The first wait after a copy-up that did not end, and the longest.
const RETRY_FIRST_MILLIS: i64 = 1_000;
const RETRY_MOST_MILLIS: i64 = 300_000;

/// What the copy-ups of lost lines did, for node stats.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelostStats {
    /// Lines waiting to be copied up, now.
    pub waiting: usize,
    /// Lines whose shard live holders keep again.
    pub kept: u64,
    /// Lines whose index is gone or another index.
    pub gone: u64,
    /// Lines of hybrid indices, needing nothing, or of deleted indices
    /// (one descriptor read tells the two apart from neither).
    pub hybrid: u64,
    /// Lines naming no index, which nothing can look up.
    pub unnamed: u64,
    /// Copy-ups that did not end and wait again: growing while `waiting`
    /// stays tells a shard no live holder serves.
    pub retried: u64,
}

impl RelostStats {
    /// The stats as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        // ALLOC: one short object a stats call.
        format!(
            "{{\"waiting\":{},\"kept\":{},\"gone\":{},\"hybrid\":{},\"unnamed\":{},\"retried\":{}}}",
            self.waiting, self.kept, self.gone, self.hybrid, self.unnamed, self.retried
        )
    }
}

/// One line waiting: its shard, its index, when to try next and the wait
/// after that.
struct Line {
    shard: String,
    index: String,
    at: i64,
    wait: i64,
}

#[derive(Default)]
struct State {
    lines: Vec<Line>,
    /// The shards of `lines`, so a shard waits once.
    shards: HashSet<String>,
    /// Indices whose mode was read: on node disks or not.
    modes: HashMap<String, bool>,
    /// Where the lines wait on disk, once the start set it.
    file: Option<Arc<RelostFile>>,
    stats: RelostStats,
}

/// The lines this node dropped at its start, copied up again.
pub struct Relost {
    copy: Arc<dyn ShardCopy>,
    state: Mutex<State>,
}

impl Relost {
    /// Copy-ups through `copy`.
    #[must_use]
    pub fn new(copy: Arc<dyn ShardCopy>) -> Self {
        Self {
            copy,
            state: Mutex::new(State::default()),
        }
    }

    /// Takes the lines waiting in `file`, and takes each line out of it
    /// once its copy-up ends.
    pub fn take_file(&self, file: Arc<RelostFile>, now: i64) {
        let lines = file.lines();
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .file = Some(file);
        self.add(&lines, now);
    }

    /// Takes the record `lines` the start dropped (`<uuid>/<n>` with
    /// ` <index>` when named), due at once; a shard already waiting once.
    pub fn add(&self, lines: &[String], now: i64) {
        let mut unnamed = Vec::new();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        for line in lines {
            let shard = oss_format::holding_key(line);
            let Some(index) = oss_format::holding_index(line) else {
                state.stats.unnamed = state.stats.unnamed.saturating_add(1);
                // ALLOC: one name a line, the caller's list.
                unnamed.push(shard.to_owned());
                continue;
            };
            // ALLOC: one name a line waiting, the start's dropped lines.
            if !state.shards.insert(shard.to_owned()) {
                continue;
            }
            // ALLOC: one line waiting, the start's dropped lines.
            state.lines.push(Line {
                shard: shard.to_owned(),
                index: index.to_owned(),
                at: now,
                wait: RETRY_FIRST_MILLIS,
            });
        }
        state.stats.waiting = state.lines.len();
        let file = state.file.clone();
        drop(state);
        forget(file.as_deref(), &unnamed);
    }

    /// The stats so far.
    #[must_use]
    pub fn stats(&self) -> RelostStats {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stats
    }

    /// Copies up at most `PER_TICK` (two) due lines at `now`: one descriptor
    /// read an index, then the repair's look and keep. No request while
    /// nothing waits.
    pub fn tick(&self, now: i64) {
        // ALLOC: at most PER_TICK lines taken out a tick.
        let due: Vec<Line> = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let mut due = Vec::new();
            let mut i = 0;
            while i < state.lines.len() && due.len() < PER_TICK {
                if state.lines.get(i).is_some_and(|l| l.at <= now) {
                    due.push(state.lines.swap_remove(i));
                } else {
                    i = i.saturating_add(1);
                }
            }
            due
        };
        if due.is_empty() {
            return;
        }
        // A deleted index's descriptor is read again, not remembered.
        self.copy.walk_started();
        // ALLOC: one name a line ended, at most PER_TICK.
        let mut ended = Vec::new();
        for mut line in due {
            let done = self.try_one(&line);
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match done {
                Some(Done::Kept) => state.stats.kept = state.stats.kept.saturating_add(1),
                Some(Done::Gone) => state.stats.gone = state.stats.gone.saturating_add(1),
                Some(Done::Hybrid) => state.stats.hybrid = state.stats.hybrid.saturating_add(1),
                None => {
                    state.stats.retried = state.stats.retried.saturating_add(1);
                    line.at = now.saturating_add(line.wait);
                    line.wait = line.wait.saturating_mul(2).min(RETRY_MOST_MILLIS);
                    state.lines.push(line);
                    state.stats.waiting = state.lines.len();
                    continue;
                }
            }
            state.stats.waiting = state.lines.len();
            if state.lines.is_empty() {
                state.modes.clear();
            }
            state.shards.remove(&line.shard);
            ended.push(line.shard);
        }
        let file = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .file
            .clone();
        forget(file.as_deref(), &ended);
    }

    /// One line's copy-up; `None` when it must be tried again.
    fn try_one(&self, line: &Line) -> Option<Done> {
        let known = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .modes
            .get(&line.index)
            .copied();
        let on_disks = match known {
            Some(on_disks) => on_disks,
            None => {
                let (_, on_disks) = self.copy.index_facts(&line.index).ok()?;
                // ALLOC: one mode an index, at most one a line waiting.
                self.state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .modes
                    .insert(line.index.clone(), on_disks);
                on_disks
            }
        };
        if !on_disks {
            // Hybrid, or the index is gone: (None, false) either way.
            return Some(Done::Hybrid);
        }
        match self.copy.copy_up(&line.index, &line.shard) {
            Ok(Copied::Kept) => Some(Done::Kept),
            Ok(Copied::Gone) => Some(Done::Gone),
            Err(_) => None,
        }
    }
}

/// Takes `shards` out of `file`; a failed write leaves them for the next
/// start, whose copy-up ends at once.
fn forget(file: Option<&RelostFile>, shards: &[String]) {
    let Some(file) = file.filter(|_| !shards.is_empty()) else {
        return;
    };
    // ALLOC: one borrowed name a shard, at most the caller's list.
    let names: Vec<&str> = shards.iter().map(String::as_str).collect();
    if let Err(e) = file.forget(&names) {
        oss_obs::warn!(
            "relost lines: ended copy-ups not written out",
            why = &e.to_string()
        );
    }
}

/// How a line ended.
enum Done {
    Kept,
    Gone,
    Hybrid,
}

#[cfg(test)]
#[path = "relost_tests.rs"]
mod tests;
