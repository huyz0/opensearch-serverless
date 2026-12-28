//! A live member's own quorum log (`docs/specs/stock-log-upkeep`, own
//! quorum log). The register keeps at most 64 epochs and refuses to open
//! one past them; this process's forgets settle only the epochs it opened,
//! so each restart leaves a closed epoch that would stay until the
//! member's `ebs` writes stop.
//!
//! The serverless own-log coverage ([`OwnCover`]) runs it: looked at only
//! while the register, as last read, keeps a closed epoch below its highest
//! that an earlier process opened (or any closed one once the register is
//! half full) past a wait, only while this process is still the member's
//! current writer, fencing through the takeover's shared readers (never
//! sealing the live epoch), forgetting the closed epochs by one swap on
//! the register as judged. Only the judgment is the member's: a shard is settled by a commit at or past the log, or
//! by its index's tombstone in the applied state ([`super::deleted()`]); a
//! head an earlier process of this member holds waits for the open of
//! whichever member Java assigns the primary, and nothing is taken.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_cluster::LeaseClock;
use oss_format::{MAX_ENSEMBLE_EPOCHS, ShardHead};
use oss_janitor::JanitorError;
use oss_janitor::node_log::{Commits, Committed, FencedLog, OwnJudged, settled_by_proof};
use oss_stock_cluster_state::ClusterState;

use super::bucket::Bucket;
use super::closed::Applied;
use super::deleted::deleted;
use super::ebs::Ebs;
use crate::writer::StoreCommits;
use crate::writer::dead_log_pass::{OwnCover, OwnReport};

/// Epochs the fence reads past which a log that is kept is warned of:
/// three quarters of the most the register keeps.
const WARN_QUORUM_EPOCHS: usize = MAX_ENSEMBLE_EPOCHS / 4 * 3;

/// Shards a warning names at most.
const WARN_SHARDS: usize = 4;

/// Commits read where an `ebs` shard's commit is, an unreadable one taken
/// as absent: a shard this process never opened (moved away, or of an
/// index deleted since) has no holder this node knows of. Absent settles
/// nothing by itself, so the head and the tombstone still decide.
pub(super) struct Unread<C>(pub(super) C);

impl Unread<StoreCommits> {
    /// The commits of `bucket`'s shards read through `ebs`'s local copies
    /// and their peers, then the bucket.
    pub(super) fn over(bucket: &Bucket, ebs: &Ebs) -> Self {
        Self(StoreCommits::new(
            &bucket.registers,
            // ALLOC: two stores in front of the bucket's, once a member.
            ebs.copies.reader_store(Arc::clone(&bucket.store)),
            &bucket.config.base,
        ))
    }
}

impl<C: Commits> Commits for Unread<C> {
    fn committed(
        &self,
        index: &str,
        uuid: &str,
        bucket: Option<&str>,
        shard: u32,
    ) -> Result<Committed, JanitorError> {
        Ok(match self.0.committed(index, uuid, bucket, shard) {
            Ok(committed) => committed,
            Err(e) => {
                // At most once a shard a try, ten minutes or more apart.
                oss_obs::warn!(
                    "a commit judged as absent: it could not be read",
                    index = index,
                    shard = shard,
                    why = e.to_string().as_str()
                );
                Committed::Absent
            }
        })
    }
}

/// The member's coverage of its own quorum log.
pub(crate) struct OwnQuorum {
    cover: OwnCover,
    node: String,
    ephemeral: String,
    heads: Arc<oss_cluster::heads::ShardHeadStore>,
    commits: Box<dyn Commits + Send + Sync>,
    clock: Arc<dyn LeaseClock>,
    holding: Arc<AtomicBool>,
    applied: Applied,
}

impl OwnQuorum {
    /// The coverage of `bucket`'s member writing through `ebs`, open while
    /// `holding` and a state is `applied`.
    pub(crate) fn over(
        bucket: &Bucket,
        ebs: &Ebs,
        holding: Arc<AtomicBool>,
        applied: Applied,
    ) -> Self {
        let config = &bucket.config;
        Self {
            cover: OwnCover::new(
                Arc::clone(&ebs.role),
                Arc::clone(&ebs.predecessors),
                &config.node_id,
                &bucket.ephemeral,
            ),
            // ALLOC: two names, once a member.
            node: config.node_id.clone(),
            ephemeral: bucket.ephemeral.clone(),
            heads: Arc::clone(&bucket.heads),
            // ALLOC: one reader, once a member.
            commits: Box::new(Unread::over(bucket, ebs)),
            clock: Arc::clone(&bucket.clock),
            holding,
            applied,
        }
    }

    /// This coverage reading commits through `commits`.
    #[cfg(test)]
    pub(super) fn reading(mut self, commits: Box<dyn Commits + Send + Sync>) -> Self {
        self.commits = commits;
        self
    }

    /// One look: a try when one is due.
    pub(crate) fn tick(&self) {
        let _ = self.tick_at(self.clock.now_millis());
    }

    /// One look at `now` (milliseconds): what a try did, when one was due.
    pub(crate) fn tick_at(&self, now: i64) -> Option<OwnReport> {
        if !self.holding.load(Ordering::Acquire) {
            return None;
        }
        let state = (self.applied)()?;
        if !self.cover.due(now) {
            return None;
        }
        let judge = |log: &dyn FencedLog| {
            let published = self.settled(log, &state);
            if !matches!(published, Ok(true)) {
                near_full(log);
            }
            Ok(OwnJudged {
                published: published.map_err(|e| e.to_string())?,
                take: Vec::new(),
            })
        };
        let report = self.cover.run_judging(judge, now);
        if let Some(why) = &report.failed {
            oss_obs::warn!(
                "the member's own quorum log was not settled",
                why = why.as_str()
            );
        } else if report.forgotten {
            oss_obs::info!(
                "the member's own quorum log settled",
                untracked = report.untracked
            );
        } else if !report.published {
            oss_obs::info!("the member's own quorum log still holds unpublished records");
        }
        Some(report)
    }

    /// Whether nothing `log` holds is still needed under `state`: each shard
    /// published past it, or its index tombstoned with no head an earlier
    /// process of this member holds.
    ///
    /// # Errors
    ///
    /// A read of the log or a head failing.
    pub(super) fn settled(
        &self,
        log: &dyn FencedLog,
        state: &ClusterState,
    ) -> Result<bool, JanitorError> {
        let earlier = |head: &ShardHead| {
            head.owner_node_id.as_deref() == Some(self.node.as_str())
                && head.owner_ephemeral_id.as_deref() != Some(self.ephemeral.as_str())
        };
        let gone = |uuid: &str| deleted(state, uuid);
        settled_by_proof(log, &self.heads, self.commits.as_ref(), &gone, &earlier)
    }
}

/// Whether a log the fence read `epochs` of is warned of when kept.
pub(super) fn crowded(epochs: usize) -> bool {
    epochs >= WARN_QUORUM_EPOCHS
}

/// Warns when `log`, kept, holds [`WARN_QUORUM_EPOCHS`] or more epochs: the
/// register refuses a new one past [`MAX_ENSEMBLE_EPOCHS`]. Names the
/// shards the log holds records of (some may be settled already); reads
/// what the fence already read.
fn near_full(log: &dyn FencedLog) {
    let Ok(epochs) = log.ends().map(|ends| ends.len()) else {
        return;
    };
    if !crowded(epochs) {
        return;
    }
    let shards = log.named().unwrap_or_default();
    // ALLOC: at most WARN_SHARDS short names, a warning only.
    let named: Vec<String> = shards
        .iter()
        .take(WARN_SHARDS)
        .map(|s| {
            format!(
                "{}[{}]",
                s.index_name.as_deref().unwrap_or(&s.index_uuid),
                s.shard
            )
        })
        .collect();
    // ALLOC: the names joined, a warning only.
    let named = named.join(",");
    oss_obs::warn!(
        "the member's own quorum log nears the epochs its register keeps",
        epochs = epochs,
        most = MAX_ENSEMBLE_EPOCHS,
        shards = shards.len(),
        named = named.as_str()
    );
}
