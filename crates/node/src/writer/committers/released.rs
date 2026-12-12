//! The log runs of shards this node let go of (docs/specs/ebs-accept,
//! EA-vi design G). A released shard's unpublished runs hold back its
//! epoch's trim, so the log keeps every later record of every shard in
//! that epoch; a successor may still replay them, so they are kept until
//! its index is gone (descriptor missing or another uuid) or its register
//! names a commit by a newer term than this node wrote them under, then
//! marked published. One look (a descriptor and a register read, one
//! more descriptor read when the index is gone) a released shard with
//! runs, at the next pass and then after a wait that doubles to five
//! minutes, at most [`MAX_LOOKS`] looks; none while nothing waits. A
//! shard given up on keeps its runs until this process ends, as before.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use oss_format::ShardKey;
use oss_writer::log::{NodeLogCommitter, Position};

/// The most released shards waiting at once; one past it is not tracked
/// and its runs wait for this process to end, as before.
pub const MAX_RELEASED: usize = 4_096;

/// The most shards a pass looks at: each look is two reads.
const PER_PASS: usize = 4;

/// The most looks at one released shard (about an hour and a half of
/// waits) before it is given up on.
pub const MAX_LOOKS: u32 = 24;

/// The first wait after a look that decided nothing, and the longest.
const FIRST_WAIT: Duration = Duration::from_secs(1);
const MOST_WAIT: Duration = Duration::from_secs(300);

/// What a look found of a released shard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Its index is gone, or a newer term published it: its runs are done.
    Done,
    /// Not decided now: looked at again later.
    Wait,
}

/// Looks at shard `shard` of index `name` (uuid `uuid`), its records
/// written under term `term`.
pub type ReleasedLook = Box<dyn Fn(&str, &str, u32, i64) -> Fate + Send + Sync>;

/// What the released-shard list counted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReleasedStats {
    /// Released shards whose runs wait now.
    pub waiting: usize,
    /// Shards whose runs were marked published.
    pub done: u64,
    /// Shards not tracked past [`MAX_RELEASED`].
    pub untracked: u64,
    /// Shards given up on after [`MAX_LOOKS`] looks.
    pub given_up: u64,
}

impl ReleasedStats {
    /// The counts as a JSON object; `None` until any shard was tracked.
    #[must_use]
    pub fn json(&self) -> Option<String> {
        let any = self.waiting > 0 || self.done > 0 || self.untracked > 0 || self.given_up > 0;
        any.then(|| {
            // ALLOC: one short object a stats call.
            format!(
                "{{\"waiting\":{},\"done\":{},\"untracked\":{},\"given_up\":{}}}",
                self.waiting, self.done, self.untracked, self.given_up
            )
        })
    }
}

/// One released shard waiting.
struct Entry {
    key: ShardKey,
    name: String,
    term: i64,
    at: Position,
    committer: Arc<NodeLogCommitter>,
    due: Instant,
    wait: Duration,
    looks: u32,
}

#[derive(Default)]
struct List {
    waiting: Vec<Entry>,
    /// Shards a pass is looking at now, and those of them opened again
    /// meanwhile, whose runs the pass must not mark.
    looking: Vec<ShardKey>,
    reopened: Vec<ShardKey>,
}

/// The released shards whose runs wait.
#[derive(Default)]
pub struct Released {
    list: Mutex<List>,
    look: OnceLock<ReleasedLook>,
    done: AtomicU64,
    untracked: AtomicU64,
    given_up: AtomicU64,
}

impl Released {
    /// Installs the look; false when one was already.
    pub fn set_look(&self, look: ReleasedLook) -> bool {
        self.look.set(look).is_ok()
    }

    /// Notes that this node let go of shard `key` of index `name`, whose
    /// records `committer` holds: tracked when it holds any unpublished.
    pub fn add(&self, key: ShardKey, name: &str, committer: &Arc<NodeLogCommitter>, now: Instant) {
        let Some(at) = committer.last_position(&key) else {
            return;
        };
        // Never admitted here: only its index gone ends it.
        let term = committer.admitted_term(&key).unwrap_or(i64::MAX);
        let mut list = self.lock();
        list.waiting.retain(|e| e.key != key);
        if list.waiting.len() >= MAX_RELEASED {
            self.untracked.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // ALLOC: one entry a released shard with runs, at most MAX_RELEASED.
        list.waiting.push(Entry {
            key,
            // ALLOC: the index's name, as above.
            name: name.to_owned(),
            term,
            at,
            committer: Arc::clone(committer),
            due: now,
            wait: FIRST_WAIT,
            looks: 0,
        });
    }

    /// This node opened shard `key` again: its runs are its own once more.
    pub fn reopened(&self, key: &ShardKey) {
        let mut list = self.lock();
        list.waiting.retain(|e| e.key != *key);
        if list.looking.contains(key) {
            // ALLOC: one key a shard opened during a look, at most PER_PASS.
            list.reopened.push(key.clone());
        }
    }

    /// Looks at up to [`PER_PASS`] due shards; marks the runs of each found
    /// done as published. Returns how many were marked.
    pub fn pass(&self, now: Instant) -> usize {
        let Some(look) = self.look.get() else {
            return 0;
        };
        let due: Vec<Entry> = {
            let mut list = self.lock();
            // ALLOC: at most PER_PASS entries taken out a pass.
            let mut due = Vec::new();
            let mut i = 0;
            while i < list.waiting.len() && due.len() < PER_PASS {
                if list.waiting.get(i).is_some_and(|e| e.due <= now) {
                    due.push(list.waiting.swap_remove(i));
                } else {
                    i = i.saturating_add(1);
                }
            }
            // ALLOC: at most PER_PASS keys.
            list.looking = due.iter().map(|e| e.key.clone()).collect();
            due
        };
        let mut marked: usize = 0;
        for mut entry in due {
            let fate = look(
                &entry.name,
                &entry.key.index_uuid,
                entry.key.shard,
                entry.term,
            );
            let mut list = self.lock();
            if list.reopened.contains(&entry.key) {
                continue;
            }
            match fate {
                Fate::Done => {
                    drop(list);
                    entry.committer.on_published(&entry.key, entry.at);
                    self.done.fetch_add(1, Ordering::Relaxed);
                    marked = marked.saturating_add(1);
                }
                Fate::Wait if entry.looks.saturating_add(1) >= MAX_LOOKS => {
                    self.given_up.fetch_add(1, Ordering::Relaxed);
                }
                Fate::Wait => {
                    entry.looks = entry.looks.saturating_add(1);
                    entry.due = now.checked_add(entry.wait).unwrap_or(now);
                    entry.wait = entry.wait.saturating_mul(2).min(MOST_WAIT);
                    list.waiting.push(entry);
                }
            }
        }
        let mut list = self.lock();
        list.looking.clear();
        list.reopened.clear();
        marked
    }

    /// Released shards waiting, shards whose runs were marked done,
    /// shards not tracked past the bound, and shards given up on after
    /// [`MAX_LOOKS`].
    #[must_use]
    pub fn stats(&self) -> ReleasedStats {
        ReleasedStats {
            waiting: self.lock().waiting.len(),
            done: self.done.load(Ordering::Relaxed),
            untracked: self.untracked.load(Ordering::Relaxed),
            given_up: self.given_up.load(Ordering::Relaxed),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, List> {
        self.list.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "released_tests.rs"]
mod tests;
