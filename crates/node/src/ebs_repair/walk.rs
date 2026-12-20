//! The repair walk (docs/specs/ebs-repair-walk): a lost holder's recorded
//! shards are copied up to the rule on live holders before its record is
//! cleared, instead of clearing it at once, with `serverless.copies.repair`
//! at `hybrid` or `serverless.storage.ebs.enabled` on. One walk at a time
//! runs on a thread of its own, so a long walk never stalls the tick that
//! finds deaths.
//!
//! A walk reads the record's lines (every chunk at first, then only the
//! chunks a partial clear kept), and for each line: an unnamed one is
//! cleared without a copy (S3 holds its commits); a named one waits for its
//! index's own grace (`index.unassigned.node_left.delayed_timeout`, read
//! once an index with the index's mode, never shorter than the cluster's),
//! then is copied up; past the give-up time after the grace it is cleared
//! without a copy, unless its index is on node disks: such a line is never
//! given up, whatever the switch says. Before each batch the lost node's
//! lease is read once (a revival ends the entry) and the coordinator
//! re-checks it is still the winner. Then the record is cleared of the
//! shards copied up or gone; the chunks it kept are read again at the next
//! walk.
//!
//! With `serverless.storage.ebs.enabled` on, a record is walked whatever
//! `serverless.copies.repair` says, unnamed lines and lines whose index
//! could not be read are kept (one could be of an index on node disks),
//! and, with the repair off, lines of indices in the object store (or
//! gone) are cleared without a copy.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use oss_cluster::holdings::Cleared;
use oss_format::PendingRepair;

use super::lines::EbsLines;
use super::{Fleet, gone, winner};

/// A copy-up's reason to wait when every holder asked had no source with
/// the files (docs/specs/ebs-health D1).
pub const NO_COPY: &str = "no_copy";

/// The most indices on node disks [`WalkStats::ebs_indices`] names.
pub const MAX_EBS_NAMED: usize = 16;

/// What the walk reads of the cluster register at each walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WalkSettings {
    /// `serverless.copies.repair` is `hybrid`: walk; else clear at once,
    /// unless `ebs`.
    pub on: bool,
    /// `serverless.storage.ebs.enabled`: indices on node disks may exist,
    /// so a lost node's record is walked whatever `on` says (its hybrid
    /// lines cleared without a copy when `on` is false), and its unnamed
    /// lines are kept: one could be of such an index.
    pub ebs: bool,
    /// `serverless.copies.repair.give_up_millis`: how long after the grace
    /// a shard still not copied up is cleared without a copy.
    pub give_up_millis: i64,
    /// Shards copied up at once.
    pub width: usize,
}

/// How a shard's copy-up ended when it did not wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Copied {
    /// Live holders keep its commit, counted without the lost node.
    Kept,
    /// Its index is gone, is another index, or lacks the shard.
    Gone,
}

/// Copies a shard up on live holders.
pub trait ShardCopy: Send + Sync {
    /// Index `index`'s own `index.unassigned.node_left.delayed_timeout`,
    /// milliseconds (`None` when unset), and whether it is on node disks:
    /// `(None, false)` when the index is gone. One descriptor read.
    ///
    /// # Errors
    ///
    /// The read failed.
    fn index_facts(&self, index: &str) -> Result<(Option<u64>, bool), String>;
    /// Has live holders keep shard `shard` (`<uuid>/<n>`) of `index`.
    ///
    /// # Errors
    ///
    /// Why it waits, as the drain names it.
    fn copy_up(&self, index: &str, shard: &str) -> Result<Copied, &'static str>;
    /// A walk starts: what was cached for the last one is read again.
    fn walk_started(&self) {}
}

/// The holdings record reads and clears a walk makes.
pub trait WalkRecords: Send + Sync {
    /// The lines of `node`'s record, keys with their index names, from
    /// `chunks` or every chunk: one read a chunk.
    ///
    /// # Errors
    ///
    /// The store's error, or a corrupt chunk.
    fn lines(
        &self,
        node: &str,
        chunks: Option<&[usize]>,
    ) -> Result<Vec<(String, Option<String>)>, String>;
    /// Clears `node`'s record after process `dead` was lost, deleting the
    /// chunks (of `chunks`, or every one) whose shards are all `repaired`;
    /// with the chunks kept.
    ///
    /// # Errors
    ///
    /// As [`WalkRecords::lines`].
    fn clear_some(
        &self,
        node: &str,
        dead: &str,
        repaired: &dyn Fn(&str) -> bool,
        chunks: Option<&[usize]>,
    ) -> Result<(Cleared, Vec<usize>), String>;
}

/// What a walk reaches.
pub struct Walk {
    /// The leases: a revival check and the winner before each batch.
    pub fleet: Arc<dyn Fleet>,
    /// The holdings records.
    pub records: Arc<dyn WalkRecords>,
    /// The copies.
    pub copy: Arc<dyn ShardCopy>,
    /// The settings, read at each tick and each walk.
    pub settings: Box<dyn Fn() -> WalkSettings + Send + Sync>,
    /// The wall clock, epoch milliseconds.
    pub now: Box<dyn Fn() -> i64 + Send + Sync>,
}

/// What the walks have done, for node stats.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalkStats {
    /// Walks ended.
    pub walks: u64,
    /// Shards copied up.
    pub copied: u64,
    /// Shards whose index was gone.
    pub gone: u64,
    /// Shards cleared without a copy past the give-up time.
    pub gave_up: u64,
    /// Unnamed lines cleared without a copy.
    pub unnamed: u64,
    /// Lines of indices in the object store, or gone, cleared without a
    /// copy while the repair is off (the record walked for lines on node
    /// disks).
    pub hybrid_cleared: u64,
    /// Lines of indices on node disks, or unnamed or unread ones that could
    /// be, not copied up at the last walk (those in their grace included):
    /// never given up nor cleared. The last walk's, of whichever entry.
    pub ebs_waiting: usize,
    /// Up to 16 (`MAX_EBS_NAMED`) indices on node disks with a line waiting
    /// at the last walk.
    pub ebs_indices: BTreeSet<String>,
    /// Index graces read.
    pub graces_read: u64,
    /// Shards still in their index's grace at the last walk.
    pub in_grace: usize,
    /// Shards that waited at the last walk, by reason.
    pub waiting: BTreeMap<&'static str, usize>,
}

impl WalkStats {
    /// The stats as a JSON object.
    #[must_use]
    pub fn json(&self) -> String {
        use std::fmt::Write as _;
        // ALLOC: one short object a stats call.
        let mut out = format!(
            "{{\"walks\":{},\"copied\":{},\"gone\":{},\"gave_up\":{},\"unnamed\":{},\
             \"hybrid_cleared\":{},\"ebs_waiting\":{},\"graces_read\":{},\"in_grace\":{},\
             \"ebs_indices\":[",
            self.walks,
            self.copied,
            self.gone,
            self.gave_up,
            self.unnamed,
            self.hybrid_cleared,
            self.ebs_waiting,
            self.graces_read,
            self.in_grace
        );
        for (n, index) in self.ebs_indices.iter().enumerate() {
            let comma = if n == 0 { "" } else { "," };
            // Index names hold no quote or backslash.
            let _ = write!(out, "{comma}\"{index}\"");
        }
        out.push_str("],\"waiting\":{");
        for (n, (reason, count)) in self.waiting.iter().enumerate() {
            let comma = if n == 0 { "" } else { "," };
            let _ = write!(out, "{comma}\"{reason}\":{count}");
        }
        out.push_str("}}");
        out
    }
}

/// How a walk ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum WalkEnd {
    /// A live process holds the node's id, or owns its record.
    Revived,
    /// Another node coordinates the entry now.
    NotWinner,
    /// The record was cleared of what was repaired; `kept` are the chunks
    /// left, read again at the next walk.
    Cleared(Cleared, Vec<usize>),
    /// A read or a clear failed.
    Failed(String),
}

/// What a walk carries back to the tick.
#[derive(Debug)]
pub(super) struct Report {
    pub(super) end: WalkEnd,
    /// Index graces known, milliseconds, and whether each index is on
    /// node disks; the ones read this walk added.
    pub(super) graces: HashMap<String, (u64, bool)>,
    /// Shards repaired so far, the ones this walk repaired added: a chunk
    /// kept for another shard is read again, and these are not copied
    /// again.
    pub(super) repaired: HashSet<String>,
    pub(super) stats: WalkStats,
    /// The lines of indices on node disks this walk left waiting.
    pub(super) ebs: EbsLines,
}

/// One walk of `entry`, coordinated by `self_id`, after the cluster
/// `grace`: reads `kept` chunks of the record (every chunk when `None`),
/// knowing `graces` and the shards `repaired` by earlier walks.
pub(super) fn run(
    walk: &Walk,
    self_id: &str,
    (entry, grace): (&PendingRepair, i64),
    kept: Option<&[usize]>,
    (graces, repaired): (HashMap<String, (u64, bool)>, HashSet<String>),
) -> Report {
    walk.copy.walk_started();
    let mut report = Report {
        end: WalkEnd::Failed(String::new()),
        graces,
        repaired,
        stats: WalkStats::default(),
        ebs: EbsLines::default(),
    };
    report.end = walk_record(walk, self_id, (entry, grace), kept, &mut report);
    report.stats.walks = 1;
    report
}

fn walk_record(
    walk: &Walk,
    self_id: &str,
    (entry, grace): (&PendingRepair, i64),
    kept: Option<&[usize]>,
    report: &mut Report,
) -> WalkEnd {
    let settings = (walk.settings)();
    let node = entry.node_id.as_str();
    if let Some(end) = still_ours(walk, self_id, node) {
        return end;
    }
    let lines = match walk.records.lines(node, kept) {
        Ok(lines) => lines,
        Err(e) => return WalkEnd::Failed(e),
    };
    let now = (walk.now)();
    let give_up = settings.give_up_millis.max(0);
    // Past the give-up time after a grace.
    let past = |grace: i64| {
        now >= entry
            .dead_since
            .saturating_add(grace)
            .saturating_add(give_up)
    };
    let repaired = &mut report.repaired;
    // ALLOC: one entry a shard to copy, at most the record's lines.
    let mut to_copy: Vec<(String, String, bool)> = Vec::new();
    let stats = &mut report.stats;
    let ebs = &mut report.ebs;
    for (key, index) in lines {
        if repaired.contains(&key) {
            continue;
        }
        let Some(index) = index else {
            if settings.ebs {
                // It could be of an index on node disks: kept.
                note_ebs(stats, None);
                continue;
            }
            // Recorded before names, or by a release: S3 holds its commits.
            stats.unnamed = stats.unnamed.saturating_add(1);
            repaired.insert(key);
            continue;
        };
        let (own, on_disks) = match report.graces.get(&index) {
            Some(own) => *own,
            None => match walk.copy.index_facts(&index) {
                Ok((own, on_disks)) => {
                    let own = (own.unwrap_or(0), on_disks);
                    stats.graces_read = stats.graces_read.saturating_add(1);
                    // ALLOC: one entry an index of the record.
                    report.graces.insert(index.clone(), own);
                    own
                }
                Err(_) if past(grace) && !settings.ebs => (grace.unsigned_abs(), false),
                Err(_) => {
                    note(stats, "error");
                    if settings.ebs {
                        // Its mode unread: it could be on node disks.
                        note_ebs(stats, None);
                    }
                    continue;
                }
            },
        };
        if !on_disks && !settings.on {
            // Walked for lines on node disks: S3 holds this one's commits.
            stats.hybrid_cleared = stats.hybrid_cleared.saturating_add(1);
            repaired.insert(key);
            continue;
        }
        // A walk starts only once the cluster's grace passed: a shorter
        // index grace was waited already (clamped to the cluster's).
        let own = i64::try_from(own).unwrap_or(i64::MAX).max(grace);
        // A line on node disks is never given up: no other copy exists.
        if !on_disks && past(own) {
            stats.gave_up = stats.gave_up.saturating_add(1);
            repaired.insert(key);
            continue;
        }
        if now < entry.dead_since.saturating_add(own) {
            stats.in_grace = stats.in_grace.saturating_add(1);
            if on_disks {
                note_ebs(stats, Some(&index));
                ebs.wait(&key, false);
            }
            continue;
        }
        to_copy.push((key, index, on_disks));
    }
    for (n, batch) in to_copy.chunks(settings.width.max(1)).enumerate() {
        if n > 0
            && let Some(end) = still_ours(walk, self_id, node)
        {
            return end;
        }
        for ((key, index, on_disks), copied) in batch.iter().zip(copy_batch(&*walk.copy, batch)) {
            match copied {
                Ok(copied) => {
                    let n = match copied {
                        Copied::Kept => &mut stats.copied,
                        Copied::Gone => &mut stats.gone,
                    };
                    *n = n.saturating_add(1);
                    // ALLOC: as above.
                    repaired.insert(key.clone());
                }
                Err(reason) => {
                    note(stats, reason);
                    if *on_disks {
                        note_ebs(stats, Some(index));
                        ebs.wait(key, reason == NO_COPY);
                    }
                }
            }
        }
    }
    // A revival or a new winner during the last batch: nothing cleared.
    if let Some(end) = still_ours(walk, self_id, node) {
        return end;
    }
    match walk.records.clear_some(
        node,
        &entry.ephemeral_id,
        &|key| repaired.contains(key),
        kept,
    ) {
        Ok((cleared, _)) if cleared.live => WalkEnd::Revived,
        Ok((cleared, kept)) => WalkEnd::Cleared(cleared, kept),
        Err(e) => WalkEnd::Failed(e),
    }
}

/// One lease read: `Revived` when a live process holds `node`'s id,
/// `NotWinner` when another node coordinates it now, else `None`.
fn still_ours(walk: &Walk, self_id: &str, node: &str) -> Option<WalkEnd> {
    let now = (walk.now)();
    match walk.fleet.lease(node) {
        Ok(Some(lease)) if !gone(&lease, now) => return Some(WalkEnd::Revived),
        Ok(_) => {}
        Err(e) => return Some(WalkEnd::Failed(e)),
    }
    (winner(node, &walk.fleet.live(), now) != Some(self_id)).then_some(WalkEnd::NotWinner)
}

/// Counts a shard waiting for `reason`.
fn note(stats: &mut WalkStats, reason: &'static str) {
    let n = stats.waiting.entry(reason).or_default();
    *n = n.saturating_add(1);
}

/// Counts a line on node disks (or one that could be) not copied up,
/// naming its index while fewer than [`MAX_EBS_NAMED`] are named.
fn note_ebs(stats: &mut WalkStats, index: Option<&str>) {
    stats.ebs_waiting = stats.ebs_waiting.saturating_add(1);
    if let Some(index) = index
        && stats.ebs_indices.len() < MAX_EBS_NAMED
        && !stats.ebs_indices.contains(index)
    {
        // ALLOC: one name, at most MAX_EBS_NAMED.
        stats.ebs_indices.insert(index.to_owned());
    }
}

/// Copies up the shards of `batch` at once, each on its own scoped thread;
/// a thread that cannot start or panics waits as an error.
fn copy_batch(
    copy: &dyn ShardCopy,
    batch: &[(String, String, bool)],
) -> Vec<Result<Copied, &'static str>> {
    std::thread::scope(|scope| {
        let started: Vec<_> = batch
            .iter()
            .map(|(key, index, _)| {
                std::thread::Builder::new()
                    .name("ebs-repair-walk".to_owned())
                    .spawn_scoped(scope, move || copy.copy_up(index, key))
            })
            // ALLOC: one handle a shard of the batch, at most `width`.
            .collect();
        started
            .into_iter()
            .map(|spawned| {
                spawned
                    .ok()
                    .and_then(|h| h.join().ok())
                    .unwrap_or(Err("error"))
            })
            // ALLOC: one outcome a shard of the batch.
            .collect()
    })
}
