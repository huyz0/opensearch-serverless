//! The S3 write-log epochs an earlier process of this node left in its
//! lease (docs/specs/node-inherited-epochs). A node restarted under the
//! same id names them ahead of its own in every lease, and nothing else
//! drops them while its lease is live: each restart would add one until the
//! lease no longer fits and the node can neither write nor enrol.
//!
//! Looked at on the first dead-log pass after start, then while some stay,
//! after a wait (ten minutes, doubling to six hours) once a judgment found
//! one still needed; a node with none makes no request. A try fences
//! exactly the inherited epochs (never this process's open ones), judges
//! each shard they name by the descriptors, as a dead node's log is, except
//! that a shard whose commit holds what they hold of it is published
//! whoever holds its head; takes the still-needed shards an earlier process
//! holds; and once every shard is published, while this process still
//! holds the lease, deletes their slots, then drops them from the lease and
//! writes it: a stop in between leaves them named for the next try.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use oss_cluster::Membership;
use oss_format::NodeLogEpoch;
use oss_janitor::node_log::Collector;
use oss_writer::log::{LeaseKeeper, LogError, NodeLogCommitter, NodeLogStore, NodeLogTakeover};

use super::super::WriterRole;
use super::super::dead_logs::Fenced;
use super::own::{FIRST_WAIT_MILLIS, MAX_TAKES, MAX_WAIT_MILLIS};

/// Inherited epochs past which a warning is logged: at most three quarters
/// of what a lease of `MAX_LEASE_BYTES` holds beside a node's fields, with
/// epoch numbers taken from the clock (pinned by a test).
pub const WARN_EPOCHS: usize = 20;

/// Slots `from` through `end` (its fence) of one epoch: (epoch, from, end).
pub type SettledRange = (u64, u64, u64);

/// What one try did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct InheritedReport {
    /// The inherited epochs judged.
    pub epochs: usize,
    /// Still-needed shards an earlier process held, taken now.
    pub taken: usize,
    /// Of those, the takes that failed (retried by the next try or a write).
    pub take_failed: usize,
    /// Every named shard was published.
    pub published: bool,
    /// The epochs' slots were deleted and the lease dropped them.
    pub forgotten: bool,
    /// Why the try failed, if it did.
    pub failed: Option<String>,
}

/// When the inherited epochs are looked at next: `None` at once.
#[derive(Debug, Default)]
struct Due {
    at: Option<i64>,
    wait: i64,
}

/// What the cover reads and writes through.
pub struct InheritedParts {
    /// The node's writer role, which takes shards.
    pub role: Arc<WriterRole>,
    /// The keeper naming the inherited epochs in the lease.
    pub keeper: Arc<LeaseKeeper>,
    /// The S3 log committer the keeper writes the lease from.
    pub committer: Arc<NodeLogCommitter>,
    /// The deployment's leases.
    pub membership: Arc<Membership>,
    /// The node id.
    pub node_id: String,
    /// This process's ephemeral id.
    pub ephemeral: String,
    /// The term its fences are recorded at.
    pub term: i64,
}

/// The node's coverage of the S3 write-log epochs its lease inherited.
pub struct InheritedCover {
    parts: InheritedParts,
    due: Mutex<Due>,
}

impl InheritedCover {
    /// The cover over `parts`.
    #[must_use]
    pub fn new(parts: InheritedParts) -> Self {
        Self {
            parts,
            due: Mutex::default(),
        }
    }

    /// Whether a try is due at `now_millis`: some epochs are inherited and
    /// no wait runs. No request.
    pub fn due(&self, now_millis: i64) -> bool {
        if self.parts.keeper.inherited().is_empty() {
            return false;
        }
        let due = self.due.lock().unwrap_or_else(PoisonError::into_inner);
        due.at.is_none_or(|at| now_millis >= at)
    }

    /// One try at `now_millis`, judging through `collector` with `buf`.
    pub fn run(
        &self,
        collector: &Collector<'_>,
        buf: &mut [u8],
        now_millis: i64,
    ) -> InheritedReport {
        let mut report = InheritedReport::default();
        let progressed = match self.attempt(collector, buf, &mut report) {
            Ok(progressed) => progressed,
            Err(why) => {
                oss_obs::warn!("inherited write-log epochs", why = why.as_str());
                report.failed = Some(why);
                false
            }
        };
        let mut due = self.due.lock().unwrap_or_else(PoisonError::into_inner);
        due.wait = if progressed || due.wait == 0 {
            FIRST_WAIT_MILLIS
        } else {
            due.wait.saturating_mul(2).min(MAX_WAIT_MILLIS)
        };
        due.at = Some(now_millis.saturating_add(due.wait));
        report
    }

    /// Whether the try made progress: a shard taken or epochs dropped.
    fn attempt(
        &self,
        collector: &Collector<'_>,
        buf: &mut [u8],
        report: &mut InheritedReport,
    ) -> Result<bool, String> {
        let parts = &self.parts;
        let inherited = parts.keeper.inherited();
        report.epochs = inherited.len();
        if inherited.is_empty() {
            return Ok(false);
        }
        if inherited.len() >= WARN_EPOCHS {
            oss_obs::warn!(
                "the lease names many write-log epochs of earlier processes",
                epochs = inherited.len()
            );
        }
        // A newer process of this node id inherited the same epochs and
        // judges them itself: this process takes and deletes nothing.
        let current = parts
            .membership
            .read(&parts.node_id)
            .map_err(text)?
            .is_some_and(|lease| !lease.revoked && lease.ephemeral_id == parts.ephemeral);
        if !current {
            return Err("this process no longer holds the node's lease".to_owned());
        }
        // ALLOC: one reader of the inherited epochs a try.
        let log = Arc::new(NodeLogTakeover::new(
            parts.keeper.log().clone(),
            // ALLOC: the inherited epochs, a lease's worth.
            inherited.clone(),
            &parts.node_id,
            parts.term,
        ));
        log.fence_all().map_err(text)?;
        let fenced = Fenced(Arc::clone(&log), None);
        let judgment = collector
            .judge_inherited(&parts.node_id, &parts.ephemeral, &fenced, buf)
            .map_err(text)?;
        report.published = judgment.published;
        for shard in judgment.take.iter().take(MAX_TAKES) {
            let info = shard
                .index_name
                .as_deref()
                .and_then(|name| parts.role.index_info(name))
                .filter(|info| info.uuid.as_str() == &*shard.index_uuid);
            let held = info.is_some_and(|info| parts.role.hold(&info, shard.shard).is_ok());
            if held {
                report.taken = report.taken.saturating_add(1);
            } else {
                report.take_failed = report.take_failed.saturating_add(1);
            }
        }
        if !judgment.published {
            return Ok(report.taken > 0);
        }
        let ends = log.ends().map_err(text)?;
        delete_settled(parts.keeper.log(), &settled_ranges(&inherited, &ends)).map_err(text)?;
        parts.keeper.forget_inherited(&inherited);
        report.forgotten = true;
        // Written now, so a take reading the lease stops fencing the deleted
        // epochs; a failure leaves it to the next renewal.
        if let Err(e) = parts.keeper.renew(&parts.committer) {
            oss_obs::warn!(
                "lease write after inherited epochs",
                why = e.to_string().as_str()
            );
        }
        oss_obs::info!(
            "earlier processes' write-log epochs settled",
            epochs = inherited.len()
        );
        Ok(true)
    }
}

/// The slots to delete of `epochs`, from the trim point the lease recorded
/// (the writer deleted below it itself) through the fence's slot in
/// `ends`, or the landed hint where the fence names none.
#[must_use]
pub fn settled_ranges(epochs: &[NodeLogEpoch], ends: &BTreeMap<u64, u64>) -> Vec<SettledRange> {
    epochs
        .iter()
        .map(|epoch| {
            let number = lease_slot(epoch.epoch);
            let end = ends
                .get(&number)
                .copied()
                .unwrap_or_else(|| lease_slot(epoch.landed));
            (number, lease_slot(epoch.trim), end)
        })
        // ALLOC: one range an epoch, at most a lease's worth.
        .collect()
}

/// Deletes the slots `ranges` name, each epoch from above its fence down
/// and the fence last ([`NodeLogStore::delete_settled`]), while the lease
/// still names them: the lease is the record of what is owed.
///
/// # Errors
///
/// [`LogError`] for a failed delete; the ranges after it are untouched.
pub fn delete_settled(log: &NodeLogStore, ranges: &[SettledRange]) -> Result<(), LogError> {
    for &(epoch, from, end) in ranges {
        log.delete_settled(epoch, from, end)?;
    }
    Ok(())
}

/// A lease's epoch number or slot as the log numbers it; never negative.
fn lease_slot(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

fn text(e: impl std::fmt::Display) -> String {
    // ALLOC: error path; one message.
    e.to_string()
}
