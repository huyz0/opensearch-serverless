//! The write logs of members that left for good
//! (`docs/specs/stock-log-upkeep`, departed members). A member's lease is
//! keyed by its `node.name`; one that never comes back leaves its lease
//! naming its epochs, so the fleet keeps reading that lease and the log's
//! blobs stay.
//!
//! A member counts as departed when the fleet read found its lease run out
//! or revoked with epochs named, and the applied cluster state lists no node
//! of its name. One member collects: the lowest `node.name` among those the
//! state lists whose lease is live, so a member cut off from the bucket is
//! never the only one that could. It fences the epochs, and drops them once
//! every shard they hold records of is published past them or its index is
//! gone and tombstoned in the applied state, never because a descriptor is
//! missing; a head the departed member still holds waits for its takeover.
//! Their slots are deleted while the lease still names them (a stop in
//! between leaves them for the next judgment), then the lease forgets them
//! by one swap a returning member wins. Nothing is read while no member is
//! departed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::Membership;
use oss_cluster::heads::ShardHeadStore;
use oss_format::{NodeLease, NodeLogEpoch, ShardHead};
use oss_janitor::JanitorError;
use oss_janitor::node_log::{NodeLogs, settled_by_proof};
use oss_stock_cluster_state::ClusterState;

use super::bucket::Bucket;
use super::closed::Applied;
use super::deleted::deleted;
use crate::writer::dead_log_pass::{delete_settled, settled_ranges};
use crate::writer::{StoreCommits, StoreNodeLogs};
use oss_writer::log::NodeLogStore;

/// The first wait after a judgment that kept a log, and the longest; each
/// doubles the last.
const FIRST_WAIT: Duration = Duration::from_secs(600);
const LONGEST_WAIT: Duration = Duration::from_secs(6 * 3600);

/// The dead leases naming write-log epochs the last fleet read found, left
/// by the lease's renewal for the pass.
#[derive(Default)]
pub(crate) struct DeadSeen(Mutex<Vec<NodeLease>>);

impl DeadSeen {
    /// Keeps `dead` as the latest found.
    pub(crate) fn set(&self, dead: Vec<NodeLease>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = dead;
    }

    fn get(&self) -> Vec<NodeLease> {
        // ALLOC: the dead members naming epochs, at most the members.
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// When a departed member's log is judged again, and the last wait.
struct Wait {
    due: Instant,
    last: Duration,
}

/// What the pass keeps between ticks.
#[derive(Default)]
struct Kept {
    waits: HashMap<String, Wait>,
    /// The epochs collected of each departed member, until a fleet read no
    /// longer finds its lease naming them: not judged again meanwhile.
    done: HashMap<String, Vec<NodeLogEpoch>>,
}

/// The pass over the departed members' logs.
pub(crate) struct Departed {
    node: String,
    membership: Arc<Membership>,
    heads: Arc<ShardHeadStore>,
    logs: StoreNodeLogs,
    commits: StoreCommits,
    seen: Arc<DeadSeen>,
    store: Arc<dyn oss_blob::BlobStore>,
    base: String,
    holding: Arc<AtomicBool>,
    applied: Applied,
    kept: Mutex<Kept>,
}

impl Departed {
    /// The pass over `bucket`'s fleet, open while `holding` and a state is
    /// `applied`.
    pub(crate) fn over(bucket: &Bucket, holding: Arc<AtomicBool>, applied: Applied) -> Self {
        let config = &bucket.config;
        let term = i64::try_from(bucket.first_epoch).unwrap_or(i64::MAX);
        Self {
            // ALLOC: one name, once a member.
            node: config.node_id.clone(),
            membership: Arc::clone(&bucket.membership),
            heads: Arc::clone(&bucket.heads),
            logs: StoreNodeLogs::new(
                &bucket.registers,
                Arc::clone(&bucket.store),
                &config.base,
                &config.node_id,
                term,
            ),
            commits: StoreCommits::new(&bucket.registers, Arc::clone(&bucket.store), &config.base),
            seen: Arc::clone(&bucket.departed),
            store: Arc::clone(&bucket.store),
            // ALLOC: one name, once a member.
            base: config.base.clone(),
            holding,
            applied,
            kept: Mutex::default(),
        }
    }

    /// One look at `now`: deletes what an earlier collection owes, then
    /// judges each departed member's log that is due, when this member is
    /// the one that collects.
    pub(crate) fn tick(&self, now: Instant) {
        if !self.holding.load(Ordering::Acquire) {
            return;
        }
        let Some(state) = (self.applied)() else {
            return;
        };
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = self.seen.get();
        let departed: Vec<NodeLease> = seen
            .iter()
            .filter(|lease| !listed(&state, &lease.node_id))
            .filter(|lease| kept.done.get(&lease.node_id) != Some(&lease.node_log))
            // ALLOC: the departed members, at most the members.
            .cloned()
            .collect();
        kept.done.retain(|name, epochs| {
            seen.iter()
                .any(|l| &l.node_id == name && &l.node_log == epochs)
        });
        kept.waits
            .retain(|name, _| departed.iter().any(|l| &l.node_id == name));
        if departed.is_empty() || !self.collects(&state) {
            return;
        }
        for lease in departed {
            let name = lease.node_id.as_str();
            if kept.waits.get(name).is_some_and(|w| now < w.due) {
                continue;
            }
            match self.collect(&lease, &state) {
                Ok(true) => {
                    kept.waits.remove(name);
                    // ALLOC: one entry a departed member collected.
                    kept.done.insert(name.to_owned(), lease.node_log.clone());
                    oss_obs::info!("a departed member's write log collected", node = name);
                }
                Ok(false) => wait(&mut kept.waits, name, now),
                Err(e) => {
                    wait(&mut kept.waits, name, now);
                    oss_obs::warn!(
                        "a departed member's write log was not collected",
                        node = name,
                        // ALLOC: error path; one message.
                        why = e.to_string().as_str()
                    );
                }
            }
        }
    }

    /// Whether this member collects: the lowest `node.name` the state lists
    /// whose lease the fleet read found live (the view holds only live
    /// leases, and this member's own while it is unexpired).
    fn collects(&self, state: &ClusterState) -> bool {
        let live = self.membership.current();
        state
            .nodes
            .nodes
            .iter()
            .map(|(_, n)| n.name.as_str())
            .filter(|name| live.iter().any(|l| l.node_id == *name))
            .min()
            == Some(self.node.as_str())
    }

    /// Collects `lease`'s log when nothing in it is needed: whether the
    /// lease forgot it.
    fn collect(&self, lease: &NodeLease, state: &ClusterState) -> Result<bool, JanitorError> {
        let name = lease.node_id.as_str();
        let epochs = &lease.node_log;
        if epochs
            .iter()
            .any(|e| e.epoch < 0 || e.trim < 0 || e.landed < 0)
        {
            return Err(JanitorError::Log("an epoch number out of range".into()));
        }
        let log = self.logs.fence(name, epochs)?;
        let held_by = |head: &ShardHead| head.owner_node_id.as_deref() == Some(name);
        let gone = |uuid: &str| deleted(state, uuid);
        if !settled_by_proof(log.as_ref(), &self.heads, &self.commits, &gone, &held_by)? {
            return Ok(false);
        }
        let settled = settled_ranges(epochs, &log.ends()?);
        // Deleted while the lease still names them, so a stop in between
        // leaves them for the next judgment.
        let store = NodeLogStore::new(Arc::clone(&self.store), &self.base, name).map_err(text)?;
        delete_settled(&store, &settled).map_err(text)?;
        // Only if the lease still names exactly these epochs and is still
        // not live: a member back under the name keeps them named, and its
        // own restart settle drops them.
        self.membership.forget_node_log(name, epochs).map_err(text)
    }
}

fn text(e: impl std::fmt::Display) -> JanitorError {
    // ALLOC: error path; one message.
    JanitorError::Log(e.to_string())
}

/// Whether the state lists a node named `name`.
fn listed(state: &ClusterState, name: &str) -> bool {
    state.nodes.nodes.iter().any(|(_, n)| n.name == name)
}

/// Doubles `name`'s wait, from the first up to the longest, warning once it
/// is the longest: the log may never settle (a shard that never publishes
/// while the departed member holds its head, or a deleted index whose
/// tombstone the graveyard already dropped).
fn wait(waits: &mut HashMap<String, Wait>, name: &str, now: Instant) {
    let last = waits
        .get(name)
        .map_or(FIRST_WAIT, |w| w.last.saturating_mul(2).min(LONGEST_WAIT));
    if last == LONGEST_WAIT {
        oss_obs::warn!(
            "a departed member's write log is still needed after hours",
            node = name
        );
    }
    let due = now.checked_add(last).unwrap_or(now);
    // ALLOC: one entry a departed member waiting.
    waits.insert(name.to_owned(), Wait { due, last });
}
