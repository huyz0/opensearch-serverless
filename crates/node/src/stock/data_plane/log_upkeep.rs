//! The write-log epochs an earlier process of this member left
//! (`docs/specs/stock-log-upkeep`). A member restarts under its
//! `node.name`, so its lease names those epochs ahead of its own, and
//! nothing else drops them: each restart would add one until the lease no
//! longer fits and the member can neither write nor enrol.
//!
//! A pass on its own thread, only while the fence holds and a state is
//! applied, fences exactly those epochs, and drops them once every shard
//! they hold records of is published past them or its index is gone and
//! tombstoned in the applied state ([`super::deleted`]); never because a
//! descriptor is missing. A lease without them lands first, then their
//! slots are deleted. Nothing is read while nothing is inherited.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_format::{NodeLogEpoch, ShardKey};
use oss_janitor::JanitorError;
use oss_janitor::node_log::{Commits, FencedLog, inherited_settled};
use oss_writer::log::{LeaseKeeper, NodeLogStore, NodeLogTakeover};

use super::bucket::Bucket;
use super::closed::Applied;
use super::deleted::deleted;
use crate::boot::renew::Renewal;
use crate::writer::StoreCommits;

/// How often the thread looks.
const EVERY: Duration = Duration::from_secs(60);
/// The first wait after a judgment that found something still needed, and
/// the longest; each doubles the last.
const FIRST_WAIT: Duration = Duration::from_secs(600);
const LONGEST_WAIT: Duration = Duration::from_secs(6 * 3600);
/// Inherited epochs past which a warning is logged: about three quarters
/// of what a lease of `MAX_LEASE_BYTES` holds beside a member's fields.
const WARN_EPOCHS: usize = 24;

/// Slots `from..to` of one epoch: (epoch, from, to).
type Range = (u64, u64, u64);

/// The slots of the epochs dropped from the lease, deleted once a lease
/// written after the drop landed.
struct Owed {
    /// [`LeaseKeeper::landed`] when they were dropped.
    after: u64,
    /// The slot ranges.
    ranges: Vec<Range>,
}

/// What the pass keeps between ticks.
#[derive(Default)]
struct Upkeep {
    due: Option<Instant>,
    wait: Option<Duration>,
    owed: Option<Owed>,
    /// The emptied epoch this process left named so numbering stays above
    /// it: not judged again.
    marker: Option<NodeLogEpoch>,
}

/// The pass: its reads and the member's lease keeper.
pub(crate) struct LogUpkeep {
    node: String,
    ephemeral: String,
    term: i64,
    keeper: Arc<LeaseKeeper>,
    log: NodeLogStore,
    heads: Arc<oss_cluster::heads::ShardHeadStore>,
    commits: Box<dyn Commits + Send + Sync>,
    holding: Arc<AtomicBool>,
    applied: Applied,
    state: Mutex<Upkeep>,
}

/// Starts the bucket's upkeep threads, once: the node pack collector on
/// `budget` and this pass, both open while `holding` and a state is
/// `applied`.
pub(crate) fn start_upkeep(
    bucket: &Bucket,
    budget: &oss_mem::MemoryBudget,
    holding: &Arc<AtomicBool>,
    applied: &Applied,
) {
    let collector = super::collect_packs(bucket, budget, Arc::clone(holding), Arc::clone(applied));
    if let Some(thread) = collector {
        // The bucket is new: nothing set it before.
        let _ = bucket.collector.set(thread);
    }
    let pass = LogUpkeep::over(bucket, Arc::clone(holding), Arc::clone(applied));
    let thread = Renewal::spawn_named("log-upkeep", EVERY, move || pass.tick(Instant::now()));
    match thread {
        Ok(thread) => {
            let _ = bucket.log_upkeep.set(thread);
        }
        Err(e) => oss_obs::warn!("write-log upkeep thread", why = e.to_string().as_str()),
    }
}

impl LogUpkeep {
    /// The pass over `bucket`'s lease and log, open while `holding` and a
    /// state is `applied`.
    pub(crate) fn over(bucket: &Bucket, holding: Arc<AtomicBool>, applied: Applied) -> Self {
        let config = &bucket.config;
        Self {
            node: config.node_id.clone(),
            ephemeral: bucket.ephemeral.clone(),
            term: i64::try_from(bucket.first_epoch).unwrap_or(i64::MAX),
            keeper: Arc::clone(&bucket.keeper),
            log: bucket.log.clone(),
            heads: Arc::clone(&bucket.heads),
            // ALLOC: one reader, once a member.
            commits: Box::new(StoreCommits::new(
                &bucket.registers,
                Arc::clone(&bucket.store),
                &config.base,
            )),
            holding,
            applied,
            state: Mutex::default(),
        }
    }

    /// One look at `now`: deletes what a landed lease no longer names, or
    /// judges the inherited epochs when due.
    pub(crate) fn tick(&self, now: Instant) {
        if !self.holding.load(Ordering::Acquire) {
            return;
        }
        let Some(state) = (self.applied)() else {
            return;
        };
        let mut upkeep = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(owed) = upkeep.owed.take() {
            upkeep.owed = self.delete(owed);
            return;
        }
        let inherited = self.keeper.inherited();
        let only_marker = upkeep.marker.is_some_and(|m| inherited == [m]);
        if inherited.is_empty() || only_marker || upkeep.due.is_some_and(|due| now < due) {
            return;
        }
        if inherited.len() >= WARN_EPOCHS {
            oss_obs::warn!(
                "the lease names many write-log epochs of earlier processes",
                epochs = inherited.len()
            );
        }
        let gone = |uuid: &str| deleted(&state, uuid);
        match self.judge(&inherited, &gone) {
            Ok(Some(ranges)) => {
                let marker = emptied(&ranges);
                let after = self.keeper.forget_inherited(&inherited, marker);
                upkeep.marker = marker;
                upkeep.owed = Some(Owed { after, ranges });
                upkeep.due = None;
                upkeep.wait = None;
                oss_obs::info!(
                    "earlier processes' write-log epochs settled",
                    epochs = inherited.len()
                );
            }
            Ok(None) => {
                let wait = upkeep
                    .wait
                    .map_or(FIRST_WAIT, |w| w.saturating_mul(2).min(LONGEST_WAIT));
                upkeep.wait = Some(wait);
                upkeep.due = now.checked_add(wait);
            }
            Err(e) => {
                upkeep.due = now.checked_add(FIRST_WAIT);
                oss_obs::warn!("write-log upkeep failed", why = e.to_string().as_str());
            }
        }
    }

    /// The slot ranges of `inherited` when nothing in them is needed.
    fn judge(
        &self,
        inherited: &[NodeLogEpoch],
        gone: &dyn Fn(&str) -> bool,
    ) -> Result<Option<Vec<Range>>, JanitorError> {
        let log = Own(NodeLogTakeover::new(
            self.log.clone(),
            inherited.to_vec(),
            &self.node,
            self.term,
        ));
        log.0.fence_all().map_err(text)?;
        let settled = inherited_settled(
            &log,
            &self.heads,
            self.commits.as_ref(),
            gone,
            (&self.node, &self.ephemeral),
        )?;
        if !settled {
            return Ok(None);
        }
        let ends = log.ends()?;
        // ALLOC: one range an inherited epoch.
        let mut ranges = Vec::with_capacity(inherited.len());
        for epoch in inherited {
            let number = lease_slot(epoch.epoch);
            // From the trim point the lease recorded through the fence.
            let from = lease_slot(epoch.trim);
            let end = ends
                .get(&number)
                .copied()
                .unwrap_or_else(|| lease_slot(epoch.landed));
            ranges.push((number, from, end.saturating_add(1)));
        }
        Ok(Some(ranges))
    }

    /// Deletes `owed` once a lease written after the drop landed; what is
    /// left when it has not, or a delete failed.
    fn delete(&self, mut owed: Owed) -> Option<Owed> {
        if self.keeper.landed() <= owed.after {
            return Some(owed);
        }
        while let Some(&(epoch, from, to)) = owed.ranges.first() {
            if let Err(e) = self.log.delete_range(epoch, from, to) {
                oss_obs::warn!(
                    "write-log upkeep delete failed",
                    why = e.to_string().as_str()
                );
                return Some(owed);
            }
            owed.ranges.remove(0);
        }
        None
    }
}

/// The highest of the epochs whose slots `ranges` are, named with nothing
/// left in it: from past the last slot deleted. The next process numbers
/// its epochs above the highest its lease names, so dropping them all would
/// let it reuse a number whose slots a fence or a slot below the trim point
/// still holds.
fn emptied(ranges: &[Range]) -> Option<NodeLogEpoch> {
    let &(epoch, _, to) = ranges.iter().max_by_key(|r| r.0)?;
    let past = i64::try_from(to).unwrap_or(i64::MAX);
    Some(NodeLogEpoch {
        epoch: i64::try_from(epoch).unwrap_or(i64::MAX),
        trim: past,
        landed: past,
    })
}

/// This member's earlier processes' epochs, fenced.
struct Own(NodeLogTakeover);

impl FencedLog for Own {
    fn named(&self) -> Result<Vec<ShardKey>, JanitorError> {
        Ok(self.0.named().map_err(text)?.into_iter().collect())
    }

    fn max_seq_no_of(&self, shard: &ShardKey) -> Result<i64, JanitorError> {
        self.0.max_seq_no_of(shard).map_err(text)
    }

    fn ends(&self) -> Result<BTreeMap<u64, u64>, JanitorError> {
        self.0.ends().map_err(text)
    }
}

/// A lease's epoch number or slot as the log numbers it; never negative.
fn lease_slot(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn text(e: impl std::fmt::Display) -> JanitorError {
    // ALLOC: error path; one message.
    JanitorError::Log(e.to_string())
}
