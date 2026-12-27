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
//!
//! A departed member that wrote `ebs` shards also leaves its quorum log: its
//! register's closed epochs and its lease's marker. Once its S3 epochs are
//! gone, the lowest-named live member the state lists that writes a quorum
//! log itself (and so reads one) re-reads the lease (still dead, the same
//! process), fences the log through the takeover's readers (closing its
//! open epochs), judges it by the same rule, then forgets the closed epochs
//! by one swap on the register as judged and clears the marker by one swap
//! a returning member wins.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::Membership;
use oss_cluster::heads::ShardHeadStore;
use oss_format::{NodeLease, NodeLogEpoch, ShardHead};
use oss_janitor::JanitorError;
use oss_janitor::node_log::{Commits, FencedQuorumLog, NodeLogs, QuorumLogs, settled_by_proof};
use oss_stock_cluster_state::ClusterState;

use super::bucket::Bucket;
use super::closed::Applied;
use super::deleted::deleted;
use super::ebs::Ebs;
use super::own_quorum::Unread;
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

/// What a departed member's lease names of its logs: its S3 epochs, its
/// quorum log marker, and the process that wrote them.
type Named = (Vec<NodeLogEpoch>, bool, String);

fn named(lease: &NodeLease) -> Named {
    // ALLOC: one entry a departed member collected, its lease's epochs.
    (
        lease.node_log.clone(),
        lease.quorum_log,
        lease.ephemeral_id.clone(),
    )
}

/// Whether `lease` names what `done` recorded. No allocation.
fn names(lease: &NodeLease, done: &Named) -> bool {
    lease.node_log == done.0 && lease.quorum_log == done.1 && lease.ephemeral_id == done.2
}

/// What the pass keeps between ticks.
#[derive(Default)]
struct Kept {
    waits: HashMap<String, Wait>,
    /// What each departed member's lease named when one of its logs was
    /// collected, until a fleet read no longer finds it naming the same:
    /// not judged again meanwhile.
    done: HashMap<String, Named>,
}

/// Reads departed members' quorum logs.
pub(crate) trait QuorumReads: Send + Sync {
    /// Closes `node`'s open quorum-log epochs and answers what its closed
    /// ones hold.
    ///
    /// # Errors
    ///
    /// [`JanitorError`] for a failed close or read.
    fn fence(&self, node: &str) -> Result<Box<dyn FencedQuorumLog + '_>, JanitorError>;

    /// Drops the reader kept for `node`.
    fn forget(&self, node: &str);
}

impl QuorumReads for StoreNodeLogs {
    fn fence(&self, node: &str) -> Result<Box<dyn FencedQuorumLog + '_>, JanitorError> {
        QuorumLogs::fence(self, node)
    }

    fn forget(&self, node: &str) {
        StoreNodeLogs::forget(self, node);
    }
}

/// The pass over the departed members' logs.
pub(crate) struct Departed {
    node: String,
    membership: Arc<Membership>,
    clock: Arc<dyn oss_cluster::LeaseClock>,
    heads: Arc<ShardHeadStore>,
    logs: StoreNodeLogs,
    commits: StoreCommits,
    seen: Arc<DeadSeen>,
    store: Arc<dyn oss_blob::BlobStore>,
    base: String,
    holding: Arc<AtomicBool>,
    applied: Applied,
    kept: Mutex<Kept>,
    quorum: Option<Box<dyn QuorumReads>>,
    /// The commits a quorum log's shards are judged by: on node disks.
    quorum_commits: Option<Unread<StoreCommits>>,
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
            clock: Arc::clone(&bucket.clock),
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
            quorum: None,
            quorum_commits: None,
        }
    }

    /// This pass, also collecting departed members' quorum logs read
    /// through `ebs`'s takeover readers, their shards' commits through its
    /// local copies.
    pub(crate) fn with_quorum(mut self, bucket: &Bucket, ebs: &Ebs) -> Self {
        let config = &bucket.config;
        let logs = StoreNodeLogs::new(
            &bucket.registers,
            Arc::clone(&bucket.store),
            &config.base,
            &config.node_id,
            i64::try_from(bucket.first_epoch).unwrap_or(i64::MAX),
        )
        .sharing(Arc::clone(&ebs.predecessors));
        self.quorum_commits = Some(Unread::over(bucket, ebs));
        // ALLOC: one reader, once a member.
        self.with_quorum_reads(Box::new(logs))
    }

    /// This pass, reading departed members' quorum logs through `quorum`.
    pub(crate) fn with_quorum_reads(mut self, quorum: Box<dyn QuorumReads>) -> Self {
        self.quorum = Some(quorum);
        self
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
            .filter(|lease| {
                !kept
                    .done
                    .get(&lease.node_id)
                    .is_some_and(|done| names(lease, done))
            })
            // ALLOC: the departed members, at most the members.
            .cloned()
            .collect();
        kept.done
            .retain(|name, done| seen.iter().any(|l| &l.node_id == name && names(l, done)));
        kept.waits
            .retain(|name, _| departed.iter().any(|l| &l.node_id == name));
        if departed.is_empty() {
            return;
        }
        let (s3, quorum) = (self.collects(&state, false), self.collects(&state, true));
        for lease in departed {
            let name = lease.node_id.as_str();
            // The S3 epochs first; the quorum log once a fleet read finds
            // the lease naming none.
            let of_quorum = lease.node_log.is_empty();
            let (part, mine) = if of_quorum {
                ("quorum", lease.quorum_log && quorum)
            } else {
                ("s3", s3)
            };
            if !mine || kept.waits.get(name).is_some_and(|w| now < w.due) {
                continue;
            }
            let collected = if of_quorum {
                self.collect_quorum(&lease, &state)
            } else {
                self.collect(&lease, &state)
            };
            match collected {
                Ok(true) => {
                    kept.waits.remove(name);
                    // ALLOC: one entry a departed member collected.
                    kept.done.insert(name.to_owned(), named(&lease));
                    oss_obs::info!(
                        "a departed member's write log collected",
                        node = name,
                        log = part
                    );
                }
                Ok(false) => wait(&mut kept.waits, name, now),
                Err(e) => {
                    wait(&mut kept.waits, name, now);
                    oss_obs::warn!(
                        "a departed member's write log was not collected",
                        node = name,
                        log = part,
                        // ALLOC: error path; one message.
                        why = e.to_string().as_str()
                    );
                }
            }
        }
    }

    /// Whether this member collects: the lowest `node.name` the state lists
    /// whose lease the fleet read found live (the view holds only live
    /// leases, and this member's own while it is unexpired); of quorum logs,
    /// the lowest of those whose lease says it writes one, this member
    /// counted only if it reads them.
    fn collects(&self, state: &ClusterState, quorum: bool) -> bool {
        if quorum && self.quorum.is_none() {
            return false;
        }
        let live = self.membership.current();
        state
            .nodes
            .nodes
            .iter()
            .map(|(_, n)| n.name.as_str())
            .filter(|name| {
                live.iter()
                    .any(|l| l.node_id == *name && (!quorum || l.quorum_log || *name == self.node))
            })
            .min()
            == Some(self.node.as_str())
    }

    /// Collects `lease`'s quorum log when nothing in it is needed: whether
    /// the register forgot its closed epochs and the lease its marker.
    fn collect_quorum(
        &self,
        lease: &NodeLease,
        state: &ClusterState,
    ) -> Result<bool, JanitorError> {
        let Some(quorum) = &self.quorum else {
            return Ok(false);
        };
        let name = lease.node_id.as_str();
        // The fleet read may be old: a member back under the name keeps
        // its log, and its open epoch is not closed under it.
        let still = self.membership.read(name).map_err(text)?;
        // Another collector already cleared it.
        if still.as_ref().is_none_or(|now| !now.quorum_log) {
            return Ok(true);
        }
        let dead = still.is_some_and(|now| {
            now.ephemeral_id == lease.ephemeral_id
                && now.quorum_log
                && (now.revoked || now.is_expired_at(self.clock.now_millis()))
        });
        if !dead {
            return Ok(false);
        }
        let log = quorum.fence(name)?;
        let held_by = |head: &ShardHead| head.owner_node_id.as_deref() == Some(name);
        let gone = |uuid: &str| deleted(state, uuid);
        let commits: &dyn Commits = match &self.quorum_commits {
            Some(on_disks) => on_disks,
            None => &self.commits,
        };
        if !settled_by_proof(log.as_ref(), &self.heads, commits, &gone, &held_by)? {
            return Ok(false);
        }
        // An epoch opened or closed since the judgment refuses the swap:
        // judged again on the next try.
        if !log.forget()? {
            return Ok(false);
        }
        drop(log);
        let cleared = self
            .membership
            .forget_quorum_log(name, &lease.ephemeral_id)
            .map_err(text)?;
        if cleared {
            quorum.forget(name);
        }
        Ok(cleared)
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
        let log = NodeLogs::fence(&self.logs, name, epochs)?;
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
