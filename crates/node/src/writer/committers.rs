//! The logs a writer stages in (docs/specs/ebs-quorum-writer): the
//! node's S3 log for every `hybrid` shard, and, on a node with the quorum
//! write log on, a second committer for the shards of `ebs` indices. A
//! shard's storage mode is final, so each held shard goes to one committer
//! for its whole life, and nothing hands a quorum position to the S3 one.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use oss_writer::bulk::IndexInfo;
use oss_writer::log::quorum::QuorumStats;
use oss_writer::log::{NodeLogCommitter, OwnReopen};

use super::WriterRole;

mod bound;
mod released;
mod roll_publish;
use super::slot::ShardSlot;
pub use released::{Fate, MAX_LOOKS, MAX_RELEASED, ReleasedLook, ReleasedStats};

/// Why an `ebs` shard does not open on a node without the quorum log.
pub(super) const NO_QUORUM_LOG: &str = "logs to the quorum write log (the ebs storage mode or index.serverless.write_log quorum) and this node writes none (serverless.wal.node_log.quorum.enabled)";

/// Why an `ebs` shard of which this process logged entries it has not
/// published does not open again here.
pub(super) const NO_EBS_TAKEOVER: &str = "logs to the quorum write log and this node's quorum write log holds entries of it not yet published in an epoch that could not be closed now: try again";

/// Why an `ebs` unit does not split.
pub(super) const NO_EBS_SPLIT: &str = "logs to the quorum write log: its units do not split yet";

/// The node's committers.
pub(super) struct Committers {
    s3: Arc<NodeLogCommitter>,
    quorum: OnceLock<Arc<NodeLogCommitter>>,
    /// The uuids of `ebs` indices a shard of opened here: a mode is final,
    /// so a trim finds its committer with the slot gone. As many as the
    /// role's index names, which it keeps the same way.
    ebs: Mutex<HashSet<String>>,
    /// The members a shard of an index on node disks checks before it
    /// opens: each must serve `ebs`.
    fleet: OnceLock<Arc<super::LiveLeases>>,
    /// Whether a shard on node disks is taken with no copy gates installed.
    ungated_on_disks: AtomicBool,
    /// Shards let go of whose log runs wait for a successor or a delete.
    released: released::Released,
    /// How long a shard on node disks may hold log records unpublished.
    bound: bound::Bound,
    /// Shards published at once after a roll past a failing peer.
    rolled: roll_publish::RollPublish,
}

impl Committers {
    pub(super) fn new(s3: Arc<NodeLogCommitter>) -> Self {
        Self {
            s3,
            quorum: OnceLock::new(),
            // ALLOC: one uuid an ebs index opened here.
            ebs: Mutex::new(HashSet::new()),
            fleet: OnceLock::new(),
            ungated_on_disks: AtomicBool::new(false),
            released: released::Released::default(),
            bound: bound::Bound::default(),
            rolled: roll_publish::RollPublish::default(),
        }
    }

    /// The S3 log's committer: every `hybrid` shard's, and what the log's
    /// window settings and commit records come from.
    pub(super) fn s3(&self) -> &Arc<NodeLogCommitter> {
        &self.s3
    }

    /// The committer of a shard, `ebs` or not.
    ///
    /// # Errors
    ///
    /// An `ebs` shard on a node without the quorum log; a shard is never
    /// opened so, this is the last fence.
    pub(super) fn of(&self, ebs: bool) -> Result<&Arc<NodeLogCommitter>, String> {
        if !ebs {
            return Ok(&self.s3);
        }
        self.quorum
            .get()
            // ALLOC: error path; one message.
            .ok_or_else(|| format!("the shard {NO_QUORUM_LOG}"))
    }

    fn has_quorum(&self) -> bool {
        self.quorum.get().is_some()
    }
}

impl WriterRole {
    /// Notes that this node let go of `key`: its log runs, if any, wait
    /// for its index to go or a newer term to publish it.
    pub(super) fn note_released(&self, key: &super::Key) {
        let (Some(committer), Some(name)) =
            (self.committer_of_key(key), self.names.name_of(&key.0))
        else {
            return;
        };
        let shard = oss_format::ShardKey::new(key.0.as_str(), key.1, Some(name.as_str()));
        self.committer
            .released
            .add(shard, &name, &committer, std::time::Instant::now());
    }

    /// This node opened `key` again: its log runs are its own once more.
    pub(super) fn note_reopened(&self, key: &super::Key) {
        let shard = oss_format::ShardKey::new(key.0.as_str(), key.1, None::<&str>);
        self.committer.released.reopened(&shard);
    }

    /// Sets how long a shard on node disks may hold log records
    /// unpublished before its writes are refused 429; zero never refuses.
    pub fn set_unpublished_bound(&self, bound: std::time::Duration) {
        self.committer.bound.set(bound);
    }

    /// Sets the bytes the quorum log may hold for shards that have not
    /// published before every write to its shards is refused 429; zero
    /// never refuses.
    pub fn set_unpublished_bytes(&self, bytes: u64) {
        self.committer.bound.set_bytes(bytes);
    }

    /// Sets whether a roll past a failing peer has every shard with
    /// unpublished writes published at once (docs/specs/ebs-quorum-roll R-d).
    pub fn set_publish_on_roll(&self, on: bool) {
        self.committer.rolled.set_on(on);
    }

    /// Groups refused for a shard past the unpublished bound.
    #[must_use]
    pub fn unpublished_refused(&self) -> u64 {
        self.committer.bound.refused()
    }

    /// The quorum log's counters with what it holds unpublished, on a
    /// node writing it.
    #[must_use]
    pub fn quorum_log_section_stats(
        &self,
    ) -> Option<(QuorumStats, crate::quorum_peer::Unpublished)> {
        let quorum = self.committer.quorum.get()?;
        let stats = quorum.quorum_stats()?;
        let unpublished = crate::quorum_peer::Unpublished {
            held_bytes: quorum.held_bytes(),
            refused_shard: self.committer.bound.refused(),
            refused_node: self.committer.bound.refused_node(),
            after_roll: self.committer.rolled.stats(),
        };
        Some((stats, unpublished))
    }

    /// Why a write to shard `key`, on the quorum write log (`ebs`; its
    /// records hold back its epoch's trim), is refused for its unpublished
    /// records, if it is.
    pub(super) fn unpublished_refusal(&self, key: &super::Key) -> Option<String> {
        let held = self.committer.quorum.get().map_or(0, |q| q.held_bytes());
        if let Some(reason) = self.committer.bound.node_refusal(held) {
            return Some(reason);
        }
        if self.committer.bound.off() {
            return None;
        }
        let waiting = self.publishing.as_ref()?.waiting_millis(key);
        self.committer.bound.refusal(waiting)
    }

    /// Installs how a released shard is looked at; false when set already.
    pub fn set_released_look(&self, look: ReleasedLook) -> bool {
        self.committer.released.set_look(look)
    }

    /// Looks at a few released shards whose log runs wait; returns how
    /// many were marked done.
    pub fn released_pass(&self) -> usize {
        self.released_pass_at(std::time::Instant::now())
    }

    /// [`Self::released_pass`] as of `now`.
    pub fn released_pass_at(&self, now: std::time::Instant) -> usize {
        self.committer.released.pass(now)
    }

    /// What the list of released shards whose log runs wait counted.
    #[must_use]
    pub fn released_stats(&self) -> ReleasedStats {
        self.committer.released.stats()
    }

    /// Stages the writes of `ebs` shards in `quorum`, a quorum log
    /// committer. False when the role has one already or `quorum` writes
    /// the S3 log.
    #[must_use]
    pub fn with_quorum_log(&self, quorum: Arc<NodeLogCommitter>) -> bool {
        quorum.is_quorum() && self.committer.quorum.set(quorum).is_ok()
    }

    /// Refuses to open a shard of an index on node disks while a member of
    /// `fleet` does not serve `ebs`. False when set already.
    pub fn with_ebs_fleet(&self, fleet: Arc<super::LiveLeases>) -> bool {
        self.committer.fleet.set(fleet).is_ok()
    }

    /// The quorum log's writer counters, on a node writing one.
    pub fn quorum_log_stats(&self) -> Option<QuorumStats> {
        self.committer.quorum.get()?.quorum_stats()
    }

    /// The lowest epoch the quorum log's register keeps closed below its
    /// highest, as last read; no request. `None` on a node writing none.
    pub fn quorum_settling(&self) -> Option<u64> {
        self.committer.quorum.get()?.quorum_settling()
    }

    /// Whether this process is still its node's current one on the quorum
    /// log, by one register read; false on a node writing none.
    pub fn quorum_still_current(&self) -> bool {
        self.committer
            .quorum
            .get()
            .is_some_and(|q| q.quorum_still_current())
    }

    /// Ends the quorum log for the node leaving, once its shards are given
    /// back (docs/specs/ebs-quorum-retire): no epoch opens again, and the
    /// epoch being written is ended and closed while the own copy and its
    /// peers still answer, each seal waiting at most `within`. Whether
    /// none of this process is left open; `None` on a node writing none.
    pub fn quorum_retire(&self, within: std::time::Duration) -> Option<bool> {
        Some(self.committer.quorum.get()?.quorum_retire(within))
    }

    /// Stops tracking what the quorum log held in epochs its register no
    /// longer lists, as `forgot` left it: the number of epochs.
    pub fn quorum_forgotten(&self, forgot: &oss_writer::log::Forgot) -> usize {
        self.committer
            .quorum
            .get()
            .map_or(0, |q| q.quorum_forgotten(forgot))
    }

    /// Changes how the quorum log waits, on a node writing one; the next
    /// append reads it.
    pub fn set_quorum_log_config(&self, config: oss_writer::log::quorum::QuorumConfig) {
        if let Some(quorum) = self.committer.quorum.get() {
            quorum.set_quorum_config(config);
        }
    }

    /// The committer `slot` stages in.
    pub(super) fn committer_for(&self, slot: &ShardSlot) -> Result<&Arc<NodeLogCommitter>, String> {
        self.committer.of(slot.ebs())
    }

    /// The committer whose position a commit of shard `key` covers: the
    /// S3 one, unless the shard's index is `ebs`. Read with no slot lock,
    /// whether or not the shard is still held.
    pub(super) fn committer_of_key(&self, key: &super::Key) -> Option<Arc<NodeLogCommitter>> {
        let ebs = self.committer.has_quorum() && super::lock(&self.committer.ebs).contains(&key.0);
        self.committer.of(ebs).ok().map(Arc::clone)
    }

    /// What the quorum log lets a reopen of shard `shard` of `index` on
    /// this process do ([`NodeLogCommitter::reopen_own`]): clean, it takes
    /// its own head back without naming itself, since no replay could find
    /// anything of it; ready, every epoch holding its entries is closed
    /// and it is taken naming this node, replaying them. Sound only
    /// because a slot is released after its last window settled and opens
    /// of a shard are serialised: no window of the shard is in flight here,
    /// and every window that landed or may have landed is tracked. Busy
    /// with no quorum log.
    pub(super) fn quorum_log_reopen(&self, index: &IndexInfo, shard: u32) -> OwnReopen {
        let key = oss_format::ShardKey::new(index.uuid.as_str(), shard, Some(index.name.as_str()));
        self.committer
            .quorum
            .get()
            .map_or(OwnReopen::Busy, |q| q.reopen_own(&key))
    }

    /// Notes that index `uuid` is `ebs`, as a shard of it opens.
    pub(super) fn note_ebs(&self, uuid: &str) {
        let mut ebs = super::lock(&self.committer.ebs);
        if !ebs.contains(uuid) {
            // ALLOC: one uuid an ebs index opened here.
            ebs.insert(uuid.to_owned());
        }
    }

    /// Whether shard `shard` of `index`, its descriptor's settings
    /// `settings`, is `ebs`: the stored mode decides as well as the cached.
    /// The index to open it as when the cache lagged the descriptor.
    ///
    /// # Errors
    ///
    /// An `ebs` shard on a node without the quorum log.
    pub(super) fn decide_ebs(
        &self,
        index: &IndexInfo,
        shard: u32,
        record: &oss_format::IndexRecord<'_>,
    ) -> Result<Option<IndexInfo>, String> {
        let quorum_logged =
            index.quorum_logged || crate::write_log::storage_quorum_logged(record.settings);
        if let Some(why) = self.refuse_open(quorum_logged) {
            // ALLOC: error path; one message.
            return Err(format!("[{}][{shard}] {why}", index.name));
        }
        // ALLOC: one index's info, only where the cache lagged the descriptor.
        Ok((quorum_logged && !index.quorum_logged).then(|| IndexInfo {
            quorum_logged,
            ..index.clone()
        }))
    }

    /// Why a new head of shard `shard` of `index`, on node disks or not
    /// (`on_disks`), must not be taken here: a member the lease thread last
    /// saw does not serve `ebs`, and would read the shard's segments from
    /// an object store that does not hold them. `None` when it may, and
    /// before the lease thread's first pass.
    pub(super) fn refuse_fleet(&self, index: &str, shard: u32, on_disks: bool) -> Option<String> {
        let why = on_disks
            .then(|| self.committer.fleet.get().and_then(|f| f.lacking_ebs()))
            .flatten()?;
        // ALLOC: error path; one message.
        Some(format!("[{index}][{shard}] is on node disks and {why}"))
    }

    /// Why the fleet cannot serve `ebs` indices: a live node whose build
    /// does not, from the leases last set (no request); `None` when every
    /// one does or none was set yet.
    pub(super) fn fleet_lacking_ebs(&self) -> Option<String> {
        self.committer.fleet.get().and_then(|f| f.lacking_ebs())
    }

    /// Lets this role take a shard on node disks while it has no copy gates,
    /// for a role that keeps no copies by design (a test rig): a take with a
    /// commit then refuses at its keep, after the head is taken. Without
    /// it such a take is refused before any head until the gates are
    /// installed.
    pub fn take_on_disks_ungated(&self) {
        self.committer
            .ungated_on_disks
            .store(true, Ordering::Relaxed);
    }

    /// Whether [`Self::take_on_disks_ungated`] was called.
    pub(super) fn takes_on_disks_ungated(&self) -> bool {
        self.committer.ungated_on_disks.load(Ordering::Relaxed)
    }

    /// Why a shard of an index `ebs` or not must not open here; `None`
    /// when it may.
    pub(super) fn refuse_open(&self, ebs: bool) -> Option<&'static str> {
        (ebs && !self.committer.has_quorum()).then_some(NO_QUORUM_LOG)
    }
}
