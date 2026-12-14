//! Shedding held shards of indices on node disks past the high disk mark
//! (docs/specs/ebs-accept, EA-vi design S): no object-store copy stands
//! behind them, so one is let go only after other holders keep it.
//!
//! A pass first sheds idle hybrid shards (no request). Still past high, it
//! looks at the idle shards kept on node disks, the ones freeing the most
//! first: one register read each. A shard holding the commit its register
//! names drops the sets below it (superseded: no byte moves). A shard
//! still held past high is then copied first: other holders keep its
//! register's commit and every set above it through this drain's gates
//! (this node their first source, never counted, as in a drain), the
//! register read again, and only then is it let go, unless a confirmation
//! of it was answered since the pass listed it. A shard this node writes
//! is never shed. The drain itself, once started, sheds nothing here.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{Evacuation, Look, Step, Waiting, split_shard};

/// Shards kept on node disks one pass looks at, at most: one register
/// read each.
pub const MAX_LOOKS: usize = 16;

/// Shards one pass copies before letting go, at most: each waits up to the
/// drain's budget for other holders.
pub const MAX_COPY_FIRST: usize = 2;

/// The longest wait after passes that shed nothing: a node kept past
/// high by shards no other holder can take reads their registers at most
/// this often.
pub const BACKOFF_MOST: Duration = Duration::from_secs(600);

/// Hybrid shards one pass sheds, at most (as the settings poll's shed).
const MAX_HYBRID: usize = crate::disk_class::shed::MAX_PER_TICK;

/// The held shards a shed pass works on.
pub trait ShedHeld: Send + Sync {
    /// Whether the disk is past the high mark now, measured afresh.
    fn past_high(&self) -> bool;
    /// Sheds one idle hybrid shard (none kept on node disks); whether one
    /// was shed.
    fn shed_hybrid(&self, idle: Duration, now: Instant, since: Instant) -> bool;
    /// Up to `max` shards kept on node disks, idle at `at` = (`idle`,
    /// `now`, `since`): idle for `idle` at `now`, a shard not answered
    /// since start counting from `since`; and not being
    /// answered, the one letting go of the most bytes first, each with its
    /// index name when known.
    fn idle_on_disks(
        &self,
        at: (Duration, Instant, Instant),
        max: usize,
    ) -> Vec<(String, Option<Arc<str>>)>;
    /// The (term, generation) of each set `shard` keeps.
    fn kept(&self, shard: &str) -> Vec<(u64, u64)>;
    /// Lets go of every set `shard` keeps below `generation`; whether any
    /// went.
    fn drop_superseded(&self, shard: &str, generation: u64) -> bool;
    /// Lets `shard` go once copied elsewhere, unless a confirmation of it
    /// is being answered or was answered at or after `listed`; whether it
    /// went.
    fn shed_copied(&self, shard: &str, listed: Instant) -> bool;
}

/// What one pass did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShedPass {
    /// Hybrid shards shed.
    pub hybrid: usize,
    /// Shards kept on node disks whose register was read.
    pub looked: usize,
    /// Shards whose sets below their register's commit were dropped.
    pub superseded: usize,
    /// Shards let go after other holders kept them.
    pub copied: usize,
    /// Shards copied whose confirmation was answered since they were
    /// listed: kept.
    pub touched: usize,
    /// Shards not shed, by reason.
    pub waiting: BTreeMap<Waiting, usize>,
}

impl ShedPass {
    /// Whether the pass let anything go.
    #[must_use]
    pub fn shed_any(&self) -> bool {
        self.hybrid > 0 || self.superseded > 0 || self.copied > 0
    }

    fn wait(&mut self, reason: Waiting) {
        let n = self.waiting.entry(reason).or_insert(0);
        *n = n.saturating_add(1);
    }
}

impl Evacuation {
    /// Sheds past the high mark: idle hybrid shards first, then idle shards
    /// kept on node disks, superseded sets and then copy-first, each shard
    /// idle for `idle` (counting from `since` for a shard not answered
    /// since start), `now` read at each step. Nothing once this drain has
    /// started or stopped, or while the disk is under high.
    pub fn shed_pass(
        &self,
        held: &dyn ShedHeld,
        (idle, since): (Duration, Instant),
        now: &dyn Fn() -> Instant,
    ) -> ShedPass {
        let mut pass = ShedPass::default();
        let draining =
            || self.started.load(Ordering::Acquire) || self.stopped.load(Ordering::Acquire);
        if draining() {
            return pass;
        }
        while pass.hybrid < MAX_HYBRID && held.past_high() && held.shed_hybrid(idle, now(), since) {
            pass.hybrid = pass.hybrid.saturating_add(1);
        }
        if !held.past_high() {
            return pass;
        }
        // Reading the walk's width applies the copy settings to the gates,
        // enforced, as at each drain walk.
        let _ = self.shards();
        let listed = now();
        for (shard, index) in held.idle_on_disks((idle, listed, since), MAX_LOOKS) {
            if draining() || !held.past_high() {
                break;
            }
            let Some(index) = index.as_deref() else {
                pass.wait(Waiting::UnknownIndex);
                continue;
            };
            let Some((uuid, number)) = split_shard(&shard) else {
                pass.wait(Waiting::Error);
                continue;
            };
            if self.writer.on_disks(&*self.commits, (index, uuid, number)) {
                pass.wait(Waiting::Writer);
                continue;
            }
            pass.looked = pass.looked.saturating_add(1);
            match self.commits.look(index, uuid, number) {
                // A gone index's shards are the GC's (docs/specs/ebs-node-gc).
                Look::Gone => continue,
                Look::Wait(reason) => {
                    pass.wait(reason);
                    continue;
                }
                Look::Commit {
                    term, generation, ..
                } => {
                    // Kept the register's commit: the older sets are
                    // superseded, and no other holder needs them.
                    if held.kept(&shard).contains(&(term, generation))
                        && held.drop_superseded(&shard, generation)
                    {
                        pass.superseded = pass.superseded.saturating_add(1);
                        if !held.past_high() {
                            break;
                        }
                    }
                }
            }
            if pass.copied.saturating_add(pass.touched) >= MAX_COPY_FIRST {
                continue;
            }
            match self.keep_elsewhere(&shard, (index, uuid, number)) {
                Ok(Step::Gone) => {}
                Err(reason) => pass.wait(reason),
                Ok(Step::Settled) => {
                    // A shard this node took to write while it was asked about.
                    if self.writer.on_disks(&*self.commits, (index, uuid, number)) {
                        pass.wait(Waiting::Writer);
                    } else if held.shed_copied(&shard, listed) {
                        pass.copied = pass.copied.saturating_add(1);
                    } else {
                        pass.touched = pass.touched.saturating_add(1);
                    }
                }
            }
        }
        pass
    }
}

impl ShedHeld for crate::local_copy::LocalCopies {
    fn past_high(&self) -> bool {
        Self::past_high(self)
    }

    fn shed_hybrid(&self, idle: Duration, now: Instant, since: Instant) -> bool {
        self.shed_one(idle, now, since).is_some()
    }

    fn idle_on_disks(
        &self,
        at: (Duration, Instant, Instant),
        max: usize,
    ) -> Vec<(String, Option<Arc<str>>)> {
        Self::idle_on_disks(self, at, max)
    }

    fn kept(&self, shard: &str) -> Vec<(u64, u64)> {
        self.kept_keys(shard)
    }

    fn drop_superseded(&self, shard: &str, generation: u64) -> bool {
        Self::drop_superseded(self, shard, generation)
    }

    fn shed_copied(&self, shard: &str, listed: Instant) -> bool {
        Self::shed_copied(self, shard, listed)
    }
}

/// When the next shed pass runs: at once while passes let something go
/// or read nothing, else after a wait doubling up to [`BACKOFF_MOST`]; at once again once
/// the disk is under high.
#[derive(Debug)]
pub struct ShedBackoff {
    first: Duration,
    wait: Duration,
    next: Option<Instant>,
}

impl ShedBackoff {
    /// Waits of `first` after the first pass that sheds nothing.
    #[must_use]
    pub fn new(first: Duration) -> Self {
        Self {
            first,
            wait: first,
            next: None,
        }
    }

    /// Whether a pass may run at `now`.
    #[must_use]
    pub fn due(&self, now: Instant) -> bool {
        self.next.is_none_or(|next| now >= next)
    }

    /// Notes `pass`, run at `now`: a pass that read no register (no idle
    /// shard kept on node disks yet) leaves the wait as it was.
    pub fn after(&mut self, pass: &ShedPass, now: Instant) {
        if pass.shed_any() {
            self.under_high();
        } else if pass.looked > 0 {
            self.next = Some(now.checked_add(self.wait).unwrap_or(now));
            self.wait = self.wait.saturating_mul(2).min(BACKOFF_MOST);
        }
    }

    /// The disk is under high: the next pass past it runs at once.
    pub fn under_high(&mut self) {
        self.wait = self.first;
        self.next = None;
    }
}
