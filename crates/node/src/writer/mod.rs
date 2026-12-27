//! The writer role of a node: applies a write to the shard's engine, stages its record in the
//! node's one write log, and acknowledges only once the log blob holding it landed. Ported from
//! `serverless/shell/src/main/java/org/opensearch/serverless/node/NodeWritePath.java`
//! (`indexUnderFence`, `appendOrRelease`): the engine runs first, as it assigns the record's
//! sequence number; a failed stage after the engine applied the write releases the shard, which
//! reopens from the log. A bulk group is applied item by item and staged with one commit.

mod apply_group;
mod bounded;
mod buckets;
pub(crate) mod capacity;
mod close;
mod committers;
#[cfg(feature = "reader")]
mod configure;
pub mod dead_log_pass;
mod dead_logs;
mod delete_retention;
mod fanout;
mod gate;
mod get;
mod growth;
pub(crate) mod hand_back;
mod heads;
pub(crate) mod hibernate;
pub(crate) mod hold;
mod incarnation;
mod janitor_pass;
mod janitor_timer;
mod lease;
mod limit;
mod logged;
mod memory;
pub(crate) mod merging;
pub mod migrate;
#[cfg(feature = "reader")]
mod percolator_check;
mod prepare;
pub(crate) use limit::now_millis;
use limit::unavailable;
pub use merging::{MergeConfig, SETTINGS as MERGE_SETTINGS};
mod count_watch;
mod live_leases;
mod newest_commit;
mod open_logged;
pub(crate) mod opener;
mod orphan_timer;
pub(crate) mod packs;
mod pipeline;
mod pipelined;
mod predecessors;
mod pressure;
pub(crate) mod proactive;
mod publish_age;
mod publish_pass;
mod publish_timer;
mod publishing;
mod redirect;
mod refresh;
mod retire;
mod routes;
mod slot;
mod snapshot;
mod split;
pub(crate) mod stored_codec;
mod tail;
mod takeover;
mod target;
pub(crate) mod tenancy;
mod tenant_hooks;
mod tombstone_pass;
mod validity;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Instant;

use apply_group::{Applied, apply_group};
use oss_format::WalRecord;
use oss_writer::admission::{Permit, WriteLimiter};
use oss_writer::bulk::{IndexInfo, Planned};
use oss_writer::index::{Refused, Written};

use incarnation::Fenced;
use publishing::Key;
use redirect::Redirects;
use slot::ShardSlot;

pub use buckets::BucketWiring;
pub use capacity::{
    EVICT_AFTER_MILLIS, EVICT_HEADROOM_PERCENT, MAX_SHARDS, PINNED_INDEXES,
    SETTINGS as CAPACITY_SETTINGS, ShardCap, ShardCapStats,
};
pub use close::Closed;
pub use committers::{Fate, MAX_LOOKS, MAX_RELEASED, ReleasedLook, ReleasedStats};
pub use dead_log_pass::{
    DeadLogParts, DeadLogPass, DeadLogReport, DeadMailbox, DeadSnapshot, OwnCover, REAPERS,
};
pub use dead_logs::{StoreCommits, StoreNodeLogs};
pub use growth::GrowthGate;
pub use hand_back::{
    ACTIVE_MILLIS as HAND_BACK_ACTIVE_MILLIS, HAND_BACK_ENABLED, PER_PASS as HAND_BACK_PER_PASS,
    SETTINGS as HAND_BACK_SETTINGS,
};
pub use heads::{HeadAdmission, ShardNames};
pub use hibernate::{
    GIVE_BACK_PER_PASS, HIBERNATE_AFTER_MILLIS, HibernatePass, KEEP_ASLEEP_MILLIS,
    SETTINGS as HIBERNATE_SETTINGS,
};
pub use incarnation::{DescriptorIncarnation, FENCE_WINDOW, Incarnation};
pub use janitor_pass::{HeldShard, JanitorPass, JanitorReport, PassLimits};
pub use janitor_timer::{JanitorTimer, SweepConfig};
pub use lease::{CopiesReport, LoadReport, MembershipLeaseWrite};
pub use live_leases::LiveLeases;
pub(crate) use live_leases::lacking_ebs;
pub use opener::{HandOver, HeadOpener, OpenRefused, ShardOpener, WARM_FETCH_MAX_BYTES};
pub use orphan_timer::{BucketMemberSweep, OrphanParts, OrphanTimer};
pub use packs::{PackConfig, SETTINGS as PACK_SETTINGS};
pub use prepare::{PREPARED_KEPT, PREPARED_MARKERS, PREPARED_NAME_BYTES, Standby};
pub use proactive::{
    Config as ProactiveConfig, ProactiveTakeover, Report as ProactiveReport,
    SETTINGS as PROACTIVE_SETTINGS,
};
pub use publish_age::publish_age_of;
pub use publish_timer::PublishTimer;
pub use publishing::{CheckpointAge, PublishPass, Publishing};
pub use routes::{NOT_OWNER, PrepareOutcome, RefreshFailure, Routes};
pub use split::{INDEX_SPLIT_MAX_UNIT_BYTES, SPLIT_ENABLED, SPLIT_SETTINGS};
pub use split::{SplitContext, SplitDone, SplitSwitch};
pub use tail::{CommitSink, RefreshVisibility, TailSink};
pub use takeover::{ModuleLoader, PinnedModules, Takeover};
pub use target::RoleTarget;
pub use tenancy::{COST_BUDGET, COST_TIER, Tenancy, tenancy_of, tenancy_settings};
pub use tenant_hooks::{TenancySink, WriteGate};
pub use tombstone_pass::{DeleteProbe, TombstoneParts, TombstonePass, TombstoneReport};

/// Why an item did not go ahead.
enum Failure {
    /// The engine refused it; it took no sequence number.
    Refused(Refused),
    /// The write could not be made durable or the shard is not held.
    Unavailable(String),
    /// The node's write limiter refused it before anything was applied.
    Throttled(String),
    /// Nothing was applied: the shard was handed back to this node, which
    /// takes the write instead.
    Moved(String),
    /// Nothing was applied yet: a migration's source guard routed it so.
    Diverted(migrate::guard::Route, Arc<migrate::guard::Guard>),
}

/// A group refused before anything was applied because the shard went to `node`.
fn moved(n: usize, node: &str) -> Vec<Result<Written, Failure>> {
    // ALLOC: one outcome an item of the group, on a group racing a hand-back.
    (0..n)
        .map(|_| Err(Failure::Moved(node.to_owned())))
        .collect()
}

/// The shards held, by index uuid and shard number.
type Held = HashMap<(String, u32), Arc<Mutex<ShardSlot>>>;

/// The commit each held shard last published, by index uuid and shard.
type Newest = HashMap<(String, u32), Arc<[u8]>>;

/// The largest commit manifest a shard's newest-commit answer holds: the
/// largest a reader reads.
pub const MAX_NEWEST_BYTES: usize = 4 << 20;

/// The shards this node writes, and the log their writes are staged in.
pub struct WriterRole {
    committer: committers::Committers,
    /// What limits the writes waiting on the log; none admits every write.
    limiter: OnceLock<WriteLimiter>,
    epoch: Instant,
    routes: Arc<dyn Routes>,
    names: Arc<ShardNames>,
    incarnation: Option<Fenced>,
    shards: Mutex<Held>,
    newest: Mutex<Newest>,
    publishing: Option<Publishing>,
    tail: OnceLock<Arc<dyn TailSink>>,
    /// Holds in the descriptor what a write added to an index's mapping.
    growth: OnceLock<growth::Growth>,
    /// Told the bucket group of each index a shard of is opened.
    tenant: tenant_hooks::TenantHooks,
    commits: OnceLock<Arc<dyn CommitSink>>,
    /// The owner's count watches of the shards held here.
    count_watch: OnceLock<Arc<crate::ism_watch::CountWatch>>,
    /// Logs each staged commit in the node log, when on.
    logged: OnceLock<oss_writer::log_commit::LoggedCommits>,
    /// How far a refresh is made visible; the code of a [`RefreshVisibility`].
    visibility: AtomicU8,
    /// The node's resident k-NN models, when it serves model fields.
    models: OnceLock<Arc<dyn oss_doc::lucene::ModelLookup>>,
    /// What opens a shard a write names and this node does not hold.
    opener: Option<Arc<dyn ShardOpener>>,
    /// What keeps a shard to one open while others open at once.
    opening: opener::OpenLocks,
    /// The live node whose head holds a shard this node was asked to write.
    redirects: Mutex<Redirects>,
    hold: hold::WriteHold,
    validity: validity::Validity,
    hibernation: hibernate::Hibernation,
    /// Shards handed back to the node placement names.
    hand_back: hand_back::HandBack,
    /// A draining node's shards that failed to move, backing off.
    drain_moves: hand_back::DrainMoves,
    /// Retired units whose writes go to their halves here, for a window.
    splits: split::Forwards,
    prepared: prepare::Prepared,
    cap: OnceLock<ShardCap>,
    counters: capacity::Counters,
    pipeline_depth: AtomicUsize,
    /// The threads bulk slices have added to apply their groups together.
    fanout_threads: AtomicUsize,
    /// How a shard this role opens merges its segments, when it does.
    merging: OnceLock<(
        oss_writer::index::MergeSettings,
        Arc<merging::NodeMergeGate>,
    )>,
    /// The node-wide write buffer pool used during a native segment flush.
    native_flush: Option<Arc<dyn oss_writer::index::FlushGate>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WriterRole {
    /// A role staging into `committer`, asking `routes` about everything it
    /// does not hold.
    pub fn new(committer: Arc<oss_writer::log::NodeLogCommitter>, routes: Arc<dyn Routes>) -> Self {
        Self {
            committer: committers::Committers::new(committer),
            limiter: OnceLock::new(),
            epoch: Instant::now(),
            routes,
            names: Arc::new(ShardNames::default()),
            incarnation: None,
            // ALLOC: one entry a shard this node writes.
            shards: Mutex::new(HashMap::new()),
            // ALLOC: empty; at most one manifest a held shard, MAX_NEWEST_BYTES each.
            newest: Mutex::new(HashMap::new()),
            publishing: None,
            tail: OnceLock::new(),
            growth: OnceLock::new(),
            tenant: tenant_hooks::TenantHooks::default(),
            commits: OnceLock::new(),
            count_watch: OnceLock::new(),
            logged: OnceLock::new(),
            visibility: AtomicU8::new(0),
            models: OnceLock::new(),
            opener: None,
            opening: opener::OpenLocks::default(),
            // ALLOC: one entry a shard another node holds that this node was asked to write.
            redirects: Mutex::new(HashMap::new()),
            hold: hold::WriteHold::default(),
            validity: validity::Validity::default(),
            hibernation: hibernate::Hibernation::default(),
            hand_back: hand_back::HandBack::default(),
            drain_moves: hand_back::DrainMoves::default(),
            splits: split::Forwards::default(),
            prepared: prepare::Prepared::default(),
            cap: OnceLock::new(),
            counters: capacity::Counters::default(),
            pipeline_depth: AtomicUsize::new(1),
            fanout_threads: AtomicUsize::new(0),
            merging: OnceLock::new(),
            native_flush: None,
        }
    }

    /// The highest sequence number the shard holds, or -1 when it is not held here.
    pub fn max_seq_no(&self, uuid: &str, shard: u32) -> i64 {
        self.slot(uuid, shard)
            .map_or(-1, |slot| lock(&slot).acked_seq_no())
    }

    /// The names of held indexes are kept in `names`, which admission
    /// shares to find a head by name.
    #[must_use]
    pub fn with_names(mut self, names: Arc<ShardNames>) -> Self {
        self.names = names;
        self
    }

    /// Confirms through `check`, at most once a `window` for an index,
    /// that a held shard's index is still the incarnation it was opened for.
    #[must_use]
    pub fn with_incarnation(
        mut self,
        check: Arc<dyn Incarnation>,
        window: std::time::Duration,
    ) -> Self {
        self.incarnation = Some(Fenced::new(check, window));
        self
    }

    /// Publishes held shards' commits as `publishing` decides, when
    /// [`Self::publish_due`] is called.
    #[must_use]
    pub fn with_publishing(mut self, publishing: Publishing) -> Self {
        self.publishing = Some(publishing);
        self
    }

    /// The shards this node holds that have a name, each with the commit it
    /// last published (none before its first publish).
    pub fn held_shards(&self) -> Vec<HeldShard> {
        // Lock order: shards, then newest, everywhere both are held.
        let shards = lock(&self.shards);
        let newest = lock(&self.newest);
        // ALLOC: one entry a shard held, at most the shards of the node.
        shards
            .keys()
            .filter_map(|key| {
                Some(HeldShard {
                    name: self.names.name_of(&key.0)?,
                    uuid: key.0.clone(),
                    shard: key.1,
                    newest: newest.get(key).cloned(),
                })
            })
            .collect()
    }

    /// Whether this node holds the shard.
    pub fn held(&self, index_uuid: &str, shard: u32) -> bool {
        // ALLOC: one key a lookup.
        lock(&self.shards).contains_key(&(index_uuid.to_owned(), shard))
    }

    fn slot(&self, uuid: &str, shard: u32) -> Option<Arc<Mutex<ShardSlot>>> {
        // ALLOC: one key a lookup.
        lock(&self.shards).get(&(uuid.to_owned(), shard)).cloned()
    }

    /// Lets go of the shard: the engine reopens from the log.
    fn release(&self, uuid: &str, shard: u32, slot: &Arc<Mutex<ShardSlot>>) {
        let mut shards = lock(&self.shards);
        // ALLOC: one key a release.
        let key = (uuid.to_owned(), shard);
        // Not a slot opened since.
        if shards.get(&key).is_some_and(|s| Arc::ptr_eq(s, slot)) {
            shards.remove(&key);
            lock(&self.newest).remove(&key);
            if let Some(p) = &self.publishing {
                p.forget(&key);
            }
            self.note_released(&key);
            self.log_forget(&key);
            if let Some(t) = self.tail.get() {
                t.released(uuid, shard);
            }
        }
    }

    /// Applies each item of a group to the shard and stages the written
    /// ones in one commit, so every written item is in the log when this
    /// returns `Ok`.
    fn group(
        &self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<Result<Written, Failure>> {
        match self.slot_or_open(index, shard) {
            Ok(slot) => self.group_on(slot, index, shard, group),
            Err(refused) => unavailable(group.len(), || refused.reason.clone()),
        }
    }

    /// Applies a group to the opened `slot` of the shard, once the write
    /// limiter admits it; a group it refuses is neither applied nor logged.
    fn group_on(
        &self,
        slot: Arc<Mutex<ShardSlot>>,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<Result<Written, Failure>> {
        // Held to the end: given back once the group's records landed or failed.
        let admitted = match self.admit_shard_group(&slot, (index, shard), group.len()) {
            Ok(permit) => permit,
            Err(refused) => return refused,
        };
        self.group_admitted(slot, index, shard, group, admitted.as_ref())
    }

    /// Applies an admitted group to the opened `slot` of the shard.
    fn group_admitted(
        &self,
        slot: Arc<Mutex<ShardSlot>>,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        permit: Option<&Permit>,
    ) -> Vec<Result<Written, Failure>> {
        if let Some(fenced) = &self.incarnation {
            match fenced.ensure(&index.name, &index.uuid) {
                Ok(true) => {}
                Ok(false) => {
                    // The index was deleted and created again: this shard
                    // serves a deleted one. Groups of it in flight finish
                    // first; the last one out releases it.
                    // `failed` is set under the slot lock, so no group is
                    // between its check and its ticket.
                    let mut held = lock(&slot);
                    let pipe = held.pipeline();
                    pipe.fail();
                    let idle = !pipe.busy();
                    if idle {
                        held.release();
                    }
                    drop(held);
                    if idle {
                        self.release(&index.uuid, shard, &slot);
                    }
                    return unavailable(group.len(), || {
                        // ALLOC: error path; one message.
                        format!(
                            "[{}] is no longer the index this shard was opened for",
                            index.name
                        )
                    });
                }
                Err(e) => return unavailable(group.len(), || e.clone()),
            }
        }
        if self.pipeline_depth.load(Ordering::Relaxed) > 1 {
            return self.group_pipelined(&slot, index, shard, group, permit);
        }
        let held = Arc::clone(&slot);
        // A caller that wants the shard quiet (a move, a sleep, a refresh)
        // goes first: this path holds the slot lock for the whole write, so
        // without stepping aside a busy shard would never let it in.
        let mut slot = loop {
            let guard = lock(&slot);
            let pipe = guard.pipeline();
            if !pipe.must_wait(usize::MAX) {
                break guard;
            }
            drop(guard);
            pipe.wait_ready(usize::MAX);
        };
        if slot.asleep() {
            // Slept after this write took the slot: wake the shard.
            drop(slot);
            return self.group(index, shard, group);
        }
        if let Some(to) = slot.moved_to() {
            return moved(group.len(), to);
        }
        if slot.released() {
            return unavailable(group.len(), || {
                // ALLOC: error path; one message.
                format!(
                    "cannot index into [{}][{shard}]: released after a failed write",
                    index.name
                )
            });
        }
        let Applied {
            mut outcomes,
            records,
            staged,
        } = apply_group(&mut slot, group, self.splits.guards.get(&index.uuid));
        let appended_at = self.limiter_now();
        let committed = self.commit_group(&mut slot, index, &records);
        if !records.is_empty() {
            self.appended(appended_at, committed.is_ok());
        }
        if let (Ok(_), Some(p), false) = (&committed, &self.publishing, records.is_empty()) {
            // ALLOC: one key a staged group.
            p.written(&(index.uuid.clone(), shard));
        }
        if let (Ok(_), Some(t)) = (&committed, self.tail.get()) {
            // ALLOC: one owned copy an acknowledged record, the keep's.
            let owned: Vec<WalRecord<'static>> =
                records.iter().cloned().map(WalRecord::into_owned).collect();
            t.acked(&index.name, &index.uuid, shard, &owned);
        }
        if let Err(e) = committed {
            // The engine holds writes the log does not: the shard reopens
            // from the log, and these writes are refused.
            slot.release();
            drop(slot);
            self.release(&index.uuid, shard, &held);
            for at in staged {
                if let Some(o) = outcomes.get_mut(at) {
                    // ALLOC: error path; one message an item.
                    *o = Err(Failure::Unavailable(e.clone()));
                }
            }
        }
        outcomes
    }
}
