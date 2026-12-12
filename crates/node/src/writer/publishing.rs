//! The publish pass of the writer role: which held shards are due, and the
//! publisher each one's commits go through.
//!
//! Ported from the publish pass of the shell's `BackgroundReconciler`
//! (`lazyPublishDue`, `SegmentPublisher.publish`): a shard's commit is
//! published when the lazy policy says so, not on every write.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_format::{ShardKey, ShardRef};
use oss_writer::log::Position;
use oss_writer::publish::ShardPublisher;

use super::BucketWiring;
use super::gate::Gates;
use super::packs::{PackConfig, Packs};
use oss_writer::publish::lazy::{LazyPublish, Policy, PublishAge};

mod checkpoint_age;
#[cfg(test)]
mod copy_gates_tests;
mod copy_gating;

pub use checkpoint_age::CheckpointAge;

/// A shard by index uuid and number.
pub(super) type Key = (String, u32);

/// What one publish pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct PublishPass {
    /// Shards published.
    pub published: usize,
    /// Shards that were due and failed, by `[uuid][shard]` and the reason;
    /// each is due again at the next pass.
    pub failed: Vec<String>,
}

/// How a role publishes: where, as whom, and when a shard is due.
pub struct Publishing {
    store: Arc<dyn BlobStore>,
    base: String,
    node_id: String,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
    lazy: Mutex<LazyPublish<Key>>,
    /// One publisher a shard, each behind its own lock: publishes of
    /// different shards run together.
    publishers: Mutex<HashMap<Key, Arc<Mutex<ShardPublisher>>>>,
    /// Held from taking a commit's snapshot to its publish, so commits are
    /// published in the order they were taken.
    gates: Gates,
    ages: Mutex<HashMap<Key, PublishAge>>,
    buckets: Option<Arc<BucketWiring>>,
    /// How many times longer a shard's writes may wait, by index uuid.
    stretch: OnceLock<Stretch>,
    /// The checkpoint age when commits are staged, else none.
    staging: Option<CheckpointAge>,
    /// How long after its oldest pack a commit may still be swapped in,
    /// when not the pack module's own deadline.
    swap_deadline: Option<Duration>,
    /// How small segment blobs are packed, when they are.
    packs: Option<Packs>,
    /// Shards with a staged commit, the register behind them.
    pending: Mutex<HashMap<Key, Pending>>,
    /// The copy gates every publisher asks before a swap, once the node
    /// installs them (docs/specs/ebs-copy-confirm).
    copy_gates: OnceLock<Arc<crate::copy_gate::CopyGates>>,
    /// Index uuids opened here on node disks, as their descriptors name them.
    on_disks: copy_gating::OnDisks,
    /// Whether this node publishes after copies: fixed when made, so the
    /// kind of publish gate never changes under a publish in flight, and
    /// nothing publishes before the copy gates are installed.
    gated: bool,
    /// On a node not made to publish after copies, the shards whose copy
    /// gate was last found on (docs/specs/ebs-opt-in): while none is and the
    /// cluster's mode is off, passes and flushes run as they always did.
    on: Mutex<std::collections::HashSet<Key>>,
}

/// How many shards a pass publishes at once with copy gates on, at least:
/// a shard waits on its holders, so one slow holder must not hold the rest.
const GATED_PASS_THREADS: usize = 8;

/// What a shard's staged commits cover, to be marked published when the
/// register is written.
#[derive(Clone, Debug)]
struct Pending {
    /// The newest log position they cover, when the shard had one.
    logged: Option<(ShardKey, Position)>,
    /// The highest sequence number they hold.
    through: i64,
    /// When the oldest write they hold was marked.
    since: u64,
}

/// By how much a shard's publish age is stretched: its index uuid in, the
/// multiplier (1 for none) out.
pub type Stretch = Arc<dyn Fn(&str) -> u64 + Send + Sync>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Publishing {
    /// Publishing into `store` under the cluster `base`, as node `node_id`,
    /// by `policy`, read against `clock` (milliseconds).
    pub fn new(
        store: Arc<dyn BlobStore>,
        base: &str,
        node_id: &str,
        policy: Policy,
        clock: Box<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        Self {
            store,
            // ALLOC: two names, once a node.
            base: base.to_owned(),
            node_id: node_id.to_owned(),
            clock,
            lazy: Mutex::new(LazyPublish::new(policy)),
            // ALLOC: one publisher a shard this node has published.
            publishers: Mutex::new(HashMap::new()),
            gates: Gates::default(),
            // ALLOC: one entry a shard of an index that sets a refresh interval.
            ages: Mutex::new(HashMap::new()),
            buckets: None,
            stretch: OnceLock::new(),
            staging: None,
            swap_deadline: None,
            packs: None,
            // ALLOC: one entry a shard with a staged commit.
            pending: Mutex::new(HashMap::new()),
            copy_gates: OnceLock::new(),
            on_disks: Mutex::default(),
            gated: false,
            // ALLOC: one entry a shard whose index gates its copies.
            on: Mutex::default(),
        }
    }

    /// [`Self::new`] with the lazy policy from `[age, max operations, tick]`
    /// milliseconds, the system clock, and staging when `checkpoint_millis`
    /// names an age.
    #[must_use]
    pub fn from_parts(
        store: Arc<dyn BlobStore>,
        base: &str,
        node_id: &str,
        policy: [u64; 3],
        checkpoint_millis: Option<u64>,
    ) -> Self {
        let tick = policy[2];
        let policy = Policy::new(policy[0], policy[1], tick);
        let mut made = Self::new(store, base, node_id, policy, Box::new(super::now_millis));
        made.staging =
            checkpoint_millis.map(|ms| CheckpointAge::new(Duration::from_millis(ms), tick));
        made
    }

    /// Stages routine commits instead of writing each one to the register,
    /// which is written once a `checkpoint` age (or by any full publish).
    #[must_use]
    pub fn with_staging(mut self, checkpoint: Duration) -> Self {
        self.staging = Some(CheckpointAge::new(checkpoint, 0));
        self
    }

    /// The checkpoint age commits are staged for, which a caller may change
    /// while the node runs; `None` when commits are not staged.
    #[must_use]
    pub fn checkpoint_age(&self) -> Option<CheckpointAge> {
        self.staging.clone()
    }

    /// Publishers swap a commit in only up to `deadline` after its oldest
    /// pack landed, instead of the pack module's deadline.
    #[must_use]
    pub fn with_swap_deadline(mut self, deadline: Duration) -> Self {
        self.swap_deadline = Some(deadline);
        self
    }

    /// Packs the small segment blobs of every shard's publishes into packs
    /// shared by the node's shards.
    #[must_use]
    pub fn with_packs(mut self, config: PackConfig) -> Self {
        self.packs = Some(Packs::new(config));
        self
    }

    /// `key` staged a commit through `max_seq_no` covering the log up to
    /// `logged`: it stays unpublished, and the log untrimmed, until the
    /// register is written.
    pub(super) fn stage_pending(
        &self,
        key: &Key,
        logged: Option<(ShardKey, Position)>,
        max_seq_no: i64,
    ) {
        // Read first: `unpublished` takes the lazy lock, then the pending.
        let since = lock(&self.lazy).unpublished_since(key);
        let since = since.unwrap_or_else(|| (self.clock)());
        let mut pending = lock(&self.pending);
        let held = pending.entry(key.clone()).or_insert(Pending {
            logged: None,
            through: -1,
            since,
        });
        held.through = held.through.max(max_seq_no);
        held.logged = match (held.logged.take(), logged) {
            (Some((shard, a)), Some((_, b))) => Some((shard, a.max(b))),
            (a, b) => a.or(b),
        };
    }

    /// What `key`'s staged commits covered, now that the register holds them
    /// or a newer commit: the log position to trim through (the newer of the
    /// pending one and `logged`) and the highest sequence number.
    pub(super) fn take_pending(
        &self,
        key: &Key,
        logged: Option<(ShardKey, Position)>,
    ) -> (Option<(ShardKey, Position)>, i64) {
        let taken = lock(&self.pending).remove(key);
        let Some(taken) = taken else {
            return (logged, -1);
        };
        let through = taken.through;
        let logged = match (taken.logged, logged) {
            (Some((shard, a)), Some((_, b))) => Some((shard, a.max(b))),
            (a, b) => a.or(b),
        };
        (logged, through)
    }

    /// The highest sequence number `key`'s staged commits hold; `None` when
    /// nothing is staged.
    pub(super) fn staged_through(&self, key: &Key) -> Option<i64> {
        lock(&self.pending).get(key).map(|held| held.through)
    }

    /// The shards with a staged commit.
    pub(super) fn staged_keys(&self) -> Vec<Key> {
        // ALLOC: one key a shard with a staged commit, once a pass.
        lock(&self.pending).keys().cloned().collect()
    }

    /// Records the commits of the shards whose descriptors name a bucket in
    /// their bucket's manifest.
    #[must_use]
    pub fn with_buckets(mut self, buckets: Arc<BucketWiring>) -> Self {
        self.buckets = Some(buckets);
        self
    }

    /// Installs how far a shard's publish age is stretched. False when one
    /// is installed already.
    pub(super) fn set_stretch(&self, stretch: Stretch) -> bool {
        self.stretch.set(stretch).is_ok()
    }

    /// A write reached `key`.
    pub(super) fn written(&self, key: &Key) {
        let now = (self.clock)();
        lock(&self.lazy).mark_written(key.clone(), now);
    }

    /// `key` was released or opened again: it is due once more. A publish of
    /// the dropped publisher still in flight is waited for, as it was when one
    /// lock covered every publisher, so a publisher made next never overlaps it.
    pub(super) fn forget(&self, key: &Key) {
        lock(&self.lazy).forget(key);
        lock(&self.pending).remove(key);
        let dropped = lock(&self.publishers).remove(key);
        if let Some(dropped) = dropped {
            // Held and let go: waits for a publish under way.
            drop(lock(&dropped));
        }
        lock(&self.ages).remove(key);
        lock(&self.on).remove(key);
        if let Some(gates) = self.copy_gates.get() {
            gates.forget_short(&key.0, key.1);
        }
    }

    /// How long `key`'s index lets a write wait, from its settings.
    pub(super) fn set_age(&self, key: &Key, age: PublishAge) {
        let mut ages = lock(&self.ages);
        if age == PublishAge::Node {
            ages.remove(key);
        } else {
            // ALLOC: one entry a shard.
            ages.insert(key.clone(), age);
        }
    }

    /// Whether `key`, written through `max_seq_no`, is due now.
    pub(super) fn due(&self, key: &Key, max_seq_no: i64) -> bool {
        let now = (self.clock)();
        let age = lock(&self.ages)
            .get(key)
            .copied()
            .unwrap_or(PublishAge::Node);
        let stretch = self.stretch.get().map_or(1, |f| f(&key.0));
        lock(&self.lazy).due_stretched(key, max_seq_no, age, stretch, now)
    }

    /// Whether `key`, written through `max_seq_no`, holds writes no commit
    /// of it covers.
    pub(super) fn unpublished(&self, key: &Key, max_seq_no: i64) -> bool {
        lock(&self.lazy).unpublished(key, max_seq_no) || lock(&self.pending).contains_key(key)
    }

    /// How long `key`'s oldest unpublished write has waited, in
    /// milliseconds; `None` when none waits or its index never publishes
    /// by age (`index.refresh_interval` -1).
    pub(super) fn waiting_millis(&self, key: &Key) -> Option<u64> {
        if lock(&self.ages).get(key) == Some(&PublishAge::Never) {
            return None;
        }
        // A staged commit's writes stay in the log until its register lands.
        let staged = lock(&self.pending).get(key).map(|p| p.since);
        let since = lock(&self.lazy).unpublished_since(key);
        let since = since.into_iter().chain(staged).min()?;
        Some((self.clock)().saturating_sub(since))
    }

    /// `key` was published through `max_seq_no`.
    pub(super) fn published(&self, key: &Key, max_seq_no: i64) {
        lock(&self.lazy).published(key.clone(), max_seq_no);
    }

    /// The register generation shard `key`'s publisher last wrote, when
    /// it has a publisher that remembers one.
    pub(super) fn last_generation(&self, key: &Key) -> Option<u64> {
        let publisher = lock(&self.publishers).get(key).map(Arc::clone)?;
        lock(&publisher).last_generation()
    }

    /// The publisher of `key`, made when it has none.
    ///
    /// # Errors
    ///
    /// The index name, uuid or base not being part of a key.
    pub(super) fn with_publisher<T>(
        &self,
        key: &Key,
        index: &str,
        run: impl FnOnce(&mut ShardPublisher, &str, u64) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.gated && self.copy_gates.get().is_none() {
            // ALLOC: error path; one message.
            return Err(String::from("copy gates not installed yet"));
        }
        let known = lock(&self.publishers).get(key).map(Arc::clone);
        let publisher = match known {
            Some(publisher) => publisher,
            None => {
                // Made outside the map's lock: a bucketed shard reads its
                // register to make one.
                let shard = ShardRef {
                    index,
                    uuid: &key.0,
                    shard: key.1,
                };
                let mut made = ShardPublisher::new(Arc::clone(&self.store), &self.base, &shard)
                    .map_err(|e| e.to_string())?;
                if let Some(deadline) = self.swap_deadline {
                    made.set_swap_deadline(deadline);
                }
                if let Some(buckets) = &self.buckets
                    && let Some(register) = buckets.register(index, key.1, &key.0)?
                {
                    made.commit_register(register);
                }
                // A publisher another caller made first is the one kept.
                // ALLOC: one publisher a shard.
                let made = Arc::new(Mutex::new(made));
                Arc::clone(lock(&self.publishers).entry(key.clone()).or_insert(made))
            }
        };
        let mut publisher = lock(&publisher);
        if let Some(gates) = self.copy_gates.get()
            && !publisher.has_copy_gate()
        {
            publisher.copy_gate(Some(self.gate_for(gates, index, key)));
        }
        publisher.use_staging(self.staging.as_ref().map(CheckpointAge::get));
        if let Some(packs) = &self.packs {
            let placement = packs.placement(
                &self.store,
                &self.base,
                &self.node_id,
                (self.clock)(),
                (index, &key.0, key.1),
            )?;
            publisher.use_packs(Some(placement));
        }
        run(&mut publisher, &self.node_id, (self.clock)())
    }
}

impl super::WriterRole {
    /// Installs the copy gates this role's publishers ask before each swap
    /// (docs/specs/ebs-copy-confirm); false when the role does not publish
    /// or has gates already.
    /// Each index's own copy count, spare count and gate mode are read from the index
    /// cache writes keep, with no request; another uuid is a miss
    /// (docs/specs/ebs-settings AC-9, docs/specs/ebs-opt-in).
    pub fn set_copy_gates(&self, gates: Arc<crate::copy_gate::CopyGates>) -> bool {
        let routes = Arc::clone(&self.routes);
        gates.set_index_copies(Box::new(move |name, uuid| {
            // ALLOC: one cached index entry cloned a rule read: a few a
            // publish round and one a gated write.
            let index = routes.cached(name)?;
            (index.uuid == uuid).then_some(index.min_copies).flatten()
        }));
        let routes = Arc::clone(&self.routes);
        gates.set_index_spares(Box::new(move |name, uuid| {
            // ALLOC: one cached index entry cloned a commit's round.
            let index = routes.cached(name)?;
            (index.uuid == uuid).then_some(index.spare).flatten()
        }));
        let routes = Arc::clone(&self.routes);
        gates.set_index_modes(Box::new(move |name, uuid| {
            use crate::copy_gate::Mode;
            use oss_writer::bulk::IndexGate;
            // ALLOC: one cached index entry cloned a mode read, as above.
            let index = routes.cached(name)?;
            let gate = (index.uuid == uuid).then_some(index.copy_gate)?;
            Some(gate.map(|g| match g {
                IndexGate::Off => Mode::Off,
                IndexGate::Observe => Mode::Observe,
                IndexGate::Enforce => Mode::Enforce,
            }))
        }));
        let routes = Arc::clone(&self.routes);
        gates.set_index_on_disks(Box::new(move |name, uuid| {
            // ALLOC: one cached index entry cloned a read, as above.
            let index = routes.cached(name)?;
            (index.uuid == uuid).then_some(index.on_disks)
        }));
        self.publishing
            .as_ref()
            .is_some_and(|p| p.set_copy_gates(Arc::clone(&gates)) || p.offer_copy_gates(gates))
    }

    /// Shard `shard` of index `index` as a peer copy reads it, from the
    /// index cache and placement with no request: the index's own copy
    /// count and the shard's writer; `None` when the index is not cached.
    pub fn shard_copies(
        &self,
        index: &str,
        shard: u32,
    ) -> Option<(Option<usize>, oss_writer::bulk::Owner)> {
        // ALLOC: one cached index entry cloned a peer copy batch.
        let info = self.routes.cached(index)?;
        let owner = self.routes.owner(&info, shard);
        Some((info.min_copies, owner))
    }

    /// The copy gates this role's publishers ask, once installed.
    #[must_use]
    pub fn copy_gates(&self) -> Option<Arc<crate::copy_gate::CopyGates>> {
        self.publishing
            .as_ref()
            .and_then(|p| p.copy_gates())
            .map(Arc::clone)
    }

    /// [`Self::copy_gates`] while some shard's publishes may go through
    /// them: what node stats show (a writer whose every shard is off shows
    /// no section, as before docs/specs/ebs-opt-in).
    #[must_use]
    pub fn gating_copy_gates(&self) -> Option<Arc<crate::copy_gate::CopyGates>> {
        let publishing = self.publishing.as_ref()?;
        publishing
            .some_gated()
            .then(|| publishing.copy_gates().map(Arc::clone))
            .flatten()
    }

    /// The checkpoint age this role stages commits for, when it publishes
    /// and stages.
    #[must_use]
    pub fn checkpoint_age(&self) -> Option<CheckpointAge> {
        self.publishing
            .as_ref()
            .and_then(Publishing::checkpoint_age)
    }
}
