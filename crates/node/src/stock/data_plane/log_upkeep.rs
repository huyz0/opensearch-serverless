//! The write-log epochs an earlier process of this member left
//! (`docs/specs/stock-log-upkeep`). A member restarts under its
//! `node.name`, so its lease names those epochs ahead of its own, and
//! nothing else drops them: each restart would add one until the lease no
//! longer fits and the member can neither write nor enrol.
//!
//! A pass on its own thread, only while the fence holds and a state is
//! applied, fences exactly those epochs, and drops them once every shard
//! they hold records of is published past them or its index is gone and
//! tombstoned in the applied state ([`super::deleted()`]); never because a
//! descriptor is missing. Their slots are deleted while the lease still
//! names them, then the lease drops them: a stop in between leaves them
//! named for the next judgment. Nothing is read while nothing is inherited.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_format::{NodeLogEpoch, ShardHead, ShardKey};
use oss_janitor::JanitorError;
use oss_janitor::node_log::{Commits, FencedLog, settled_by_proof};
use oss_writer::log::{LeaseKeeper, NodeLogStore, NodeLogTakeover};

use super::bucket::Bucket;
use super::closed::Applied;
use super::deleted::deleted;
use super::departed::Departed;
use super::own_quorum::OwnQuorum;
use crate::boot::renew::Renewal;
use crate::writer::StoreCommits;
pub(crate) use crate::writer::dead_log_pass::WARN_EPOCHS;
use crate::writer::dead_log_pass::{SettledRange, delete_settled, settled_ranges};

/// How often the thread looks.
const EVERY: Duration = Duration::from_secs(60);
/// The first wait after a judgment that found something still needed, and
/// the longest; each doubles the last.
const FIRST_WAIT: Duration = Duration::from_secs(600);
const LONGEST_WAIT: Duration = Duration::from_secs(6 * 3600);
/// What the pass keeps between ticks.
#[derive(Default)]
struct Upkeep {
    due: Option<Instant>,
    wait: Option<Duration>,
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
/// `budget`, and this pass with the departed members' ([`Departed`]) on one
/// thread, all open while `holding` and a state is `applied`; on a member
/// serving `ebs`, departed members' quorum logs read through its takeover's
/// readers, and its own quorum log covered ([`OwnQuorum`]).
pub(crate) fn start_upkeep(
    bucket: &Bucket,
    budget: &oss_mem::MemoryBudget,
    (holding, applied): (&Arc<AtomicBool>, &Applied),
    ebs: Option<&super::ebs::Ebs>,
) {
    let collector = super::collect_packs(bucket, budget, Arc::clone(holding), Arc::clone(applied));
    if let Some(thread) = collector {
        // The bucket is new: nothing set it before.
        let _ = bucket.collector.set(thread);
    }
    let pass = LogUpkeep::over(bucket, Arc::clone(holding), Arc::clone(applied));
    let mut departed = Departed::over(bucket, Arc::clone(holding), Arc::clone(applied));
    let mut own = None;
    if let Some(ebs) = ebs {
        departed = departed.with_quorum(bucket, ebs);
        own = Some(OwnQuorum::over(
            bucket,
            ebs,
            Arc::clone(holding),
            Arc::clone(applied),
        ));
    }
    let thread = Renewal::spawn_named("log-upkeep", EVERY, move || {
        let now = Instant::now();
        pass.tick(now);
        departed.tick(now);
        if let Some(own) = &own {
            own.tick();
        }
    });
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

    /// One look at `now`: judges the inherited epochs when due, and once
    /// nothing in them is needed deletes their slots, then drops them.
    pub(crate) fn tick(&self, now: Instant) {
        if !self.holding.load(Ordering::Acquire) {
            return;
        }
        let Some(state) = (self.applied)() else {
            return;
        };
        let mut upkeep = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let inherited = self.keeper.inherited();
        if inherited.is_empty() || upkeep.due.is_some_and(|due| now < due) {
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
                // The lease names the epochs until their slots are gone: a
                // stop in between leaves them for the next judgment.
                if let Err(e) = delete_settled(&self.log, &ranges) {
                    upkeep.due = now.checked_add(FIRST_WAIT);
                    oss_obs::warn!(
                        "write-log upkeep delete failed",
                        // ALLOC: error path; one message.
                        why = e.to_string().as_str()
                    );
                    return;
                }
                self.keeper.forget_inherited(&inherited);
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
    ) -> Result<Option<Vec<SettledRange>>, JanitorError> {
        let log = Own(NodeLogTakeover::new(
            self.log.clone(),
            inherited.to_vec(),
            &self.node,
            self.term,
        ));
        log.0.fence_all().map_err(text)?;
        // A head an earlier process of this member still holds waits for
        // the takeover that replays it.
        let earlier = |head: &ShardHead| {
            head.owner_node_id.as_deref() == Some(self.node.as_str())
                && head.owner_ephemeral_id.as_deref() != Some(self.ephemeral.as_str())
        };
        let settled = settled_by_proof(&log, &self.heads, self.commits.as_ref(), gone, &earlier)?;
        if !settled {
            return Ok(None);
        }
        Ok(Some(settled_ranges(inherited, &log.ends()?)))
    }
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

fn text(e: impl std::fmt::Display) -> JanitorError {
    // ALLOC: error path; one message.
    JanitorError::Log(e.to_string())
}
