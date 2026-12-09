//! Taking, before a write asks, the shards a dead node's write log still
//! holds records for.
//!
//! A node that dies leaves its lease naming the epochs of its log. The log's
//! last header names every shard with records not yet published, and only
//! those need work: the rest are durable in their published commits and are
//! taken lazily by their next write. Two designated reapers per dead node
//! fence the log, read the shards it names and take each through the same
//! open a write would make, so no registry of a node's shards is written or
//! listed. Nothing here is needed for correctness: a take that does not
//! happen is a lazy take later. ADR 0021.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_cluster::Refreshed;
use oss_cluster::placement::reapers_for;
use oss_format::{NodeLease, NodeLogEpoch, ShardKey};
use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting};
use oss_writer::bulk::IndexInfo;
use oss_writer::log::{LogError, NodeLogTakeover, TakeoverError};
use oss_writer::takeover::{LogClass, Predecessors};

use super::{OpenRefused, WriterRole, lock};

/// `serverless.takeover.proactive.enabled`: take the shards a dead node's
/// log names before a write asks. Default `true`.
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.takeover.proactive.enabled",
    true,
    Scope::Node,
    "Take the shards a dead node's write log still holds unpublished records for as soon as \
     its lease is seen to have lapsed, instead of when a write reaches them.",
);

/// `serverless.takeover.proactive.reapers`: how many nodes act for one dead
/// node. Default 2.
pub const REAPERS: LongSetting = LongSetting::new(
    "serverless.takeover.proactive.reapers",
    2,
    1,
    16,
    Scope::Node,
    "How many live writers take a dead node's shards: the first at once, each next one a \
     refresh interval later and only for what is still not taken.",
);

/// `serverless.takeover.proactive.max_concurrent`: shards one pass takes at
/// a time. Default 16.
pub const MAX_CONCURRENT: LongSetting = LongSetting::new(
    "serverless.takeover.proactive.max_concurrent",
    16,
    1,
    64,
    Scope::Node,
    "How many shards of a dead node one pass takes at the same time, each restored into memory.",
);

/// `serverless.takeover.proactive.pass_millis`: how long a pass may start
/// takes for. Default 60,000.
pub const PASS_MILLIS: LongSetting = LongSetting::new(
    "serverless.takeover.proactive.pass_millis",
    60_000,
    1,
    3_600_000,
    Scope::Node,
    "How long a pass over one dead node starts taking shards for, in milliseconds; shards it \
     did not reach are taken by a later pass or by the next write.",
);

/// `serverless.takeover.proactive.rust_reapers_only`: pick the reapers among
/// the live members of this build only. Default `true`.
pub const RUST_REAPERS_ONLY: BoolSetting = BoolSetting::new(
    "serverless.takeover.proactive.rust_reapers_only",
    true,
    Scope::Node,
    "Choose the nodes that take a dead node's shards only among live members of this build: a \
     node of another build never runs the pass, so a shard left to it would wait for a write.",
);

/// The longest log header a pass reads: a header over it is refused from its
/// prefix and its shards are left to the lazy path.
pub const MAX_HEADER_BYTES: u64 = 8 << 20;

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ENABLED.setting(),
    REAPERS.setting(),
    MAX_CONCURRENT.setting(),
    PASS_MILLIS.setting(),
    RUST_REAPERS_ONLY.setting(),
];

/// The pass's settings, as the node read them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The `ENABLED` setting.
    pub enabled: bool,
    /// The `REAPERS` setting.
    pub reapers: usize,
    /// The `MAX_CONCURRENT` setting.
    pub max_concurrent: usize,
    /// The `PASS_MILLIS` setting.
    pub pass: Duration,
    /// The `RUST_REAPERS_ONLY` setting.
    pub rust_reapers_only: bool,
    /// How long each reaper after the first waits past the lease's expiry:
    /// one refresh interval, per rank.
    pub stagger_millis: i64,
}

/// What one pass came to.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// Shards the log named.
    pub named: usize,
    /// Shards this node now holds because of the pass.
    pub taken: usize,
    /// Shards left alone: no index name in the header, an index since
    /// deleted or recreated, a shard number past the index's, or a shard a
    /// live node holds.
    pub skipped: usize,
    /// Shards whose take failed or was not started before the deadline: a
    /// later pass or the next write takes them.
    pub deferred: usize,
    /// Whether the log's last header was over the cap and left unread: its
    /// shards are all lazy.
    pub header_refused: bool,
}

/// How one take ended.
enum Taken {
    /// This node holds the shard.
    Held,
    /// A live node holds it: nothing here to take, now or on a later pass.
    Elsewhere,
    /// The take failed or found no room; a later pass or a write retries.
    Failed,
}

impl Taken {
    /// A refusal naming the dead node itself is a failed take (its claim
    /// had not lapsed for the head, or the swap was lost), not a live holder.
    fn of(result: Result<(), OpenRefused>, dead: &str) -> Self {
        match result {
            Ok(()) => Self::Held,
            Err(OpenRefused {
                holder: Some(holder),
                ..
            }) if holder != dead => Self::Elsewhere,
            Err(_) => Self::Failed,
        }
    }
}

/// The longest wait is this many times the first.
const BACKOFF_CAP: i64 = 64;

/// Why a pass read no shards of a dead node's logs.
enum Unread {
    /// A last header was over the cap: its shards are left to writes.
    HeaderRefused,
    /// A log could not be read now.
    Failed,
}

/// Which death of a node a pass was over: the S3 epochs its lease named
/// and the process that died (a quorum log is named by no epochs).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    epochs: Vec<NodeLogEpoch>,
    process: String,
}

impl Seen {
    fn of(dead: &NodeLease) -> Self {
        Self {
            // ALLOC: the epochs and process of one dead node, once a pass.
            epochs: dead.node_log.clone(),
            process: dead.ephemeral_id.clone(),
        }
    }
}

/// What became of a pass over one dead node's epochs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Attempt {
    /// Every shard the logs named was taken or skipped.
    Finished(Seen),
    /// A log could not be read, or a shard was not taken: tried again no
    /// sooner than `at`, after a wait that doubles at each failure.
    Retry { seen: Seen, at: i64, wait: i64 },
}

impl Attempt {
    fn blocks(&self, dead: &NodeLease, now_millis: i64) -> bool {
        let same = |seen: &Seen| seen.epochs == dead.node_log && seen.process == dead.ephemeral_id;
        match self {
            Self::Finished(done) => same(done),
            Self::Retry { seen, at, .. } => same(seen) && now_millis < *at,
        }
    }
}

/// The proactive take of a dead node's shards.
pub struct ProactiveTakeover {
    node_id: String,
    config: Config,
    role: Arc<WriterRole>,
    predecessors: Arc<Predecessors>,
    /// What became of the last pass over each dead node, so a later refresh
    /// does not start it again at once.
    done: Mutex<HashMap<String, Attempt>>,
    max_header_bytes: u64,
    running: AtomicBool,
}

impl ProactiveTakeover {
    /// A pass for node `node_id`, taking through `role`, reading each dead
    /// node's log through `predecessors` (the one the role's opener uses, so
    /// a fence is made once).
    #[must_use]
    pub fn new(
        node_id: &str,
        config: Config,
        role: Arc<WriterRole>,
        predecessors: Arc<Predecessors>,
    ) -> Self {
        Self {
            // ALLOC: one name, once a node.
            node_id: node_id.to_owned(),
            config,
            role,
            predecessors,
            // ALLOC: one entry a dead node a pass finished, bounded by the fleet.
            done: Mutex::new(HashMap::new()),
            max_header_bytes: MAX_HEADER_BYTES,
            running: AtomicBool::new(false),
        }
    }

    /// Refuses a log header over `bytes` instead of the default 8 MiB.
    #[must_use]
    pub fn with_max_header_bytes(mut self, bytes: u64) -> Self {
        self.max_header_bytes = bytes;
        self
    }

    /// Whether this node may be a reaper of `dead_id` under `live`: among the
    /// first `reapers + 1` there, filtered to this build or not, which is a
    /// superset of [`ProactiveTakeover::due`] and of the log collector.
    #[must_use]
    pub fn may_reap(&self, dead_id: &str, live: &[NodeLease]) -> bool {
        let spare = self.config.reapers.saturating_add(1);
        let only = reapers_for(
            dead_id,
            live.iter().filter(|l| crate::read_forward::same_build(l)),
            spare,
        );
        let any = reapers_for(
            dead_id,
            live.iter(),
            super::dead_log_pass::REAPERS.saturating_add(1),
        );
        only.contains(&self.node_id.as_str()) || any.contains(&self.node_id.as_str())
    }

    /// The dead nodes of `refreshed` this node acts for at `now_millis`:
    /// those it is a reaper of whose turn has come and whose epochs it has
    /// not already finished.
    #[must_use]
    pub fn due<'a>(&self, refreshed: &'a Refreshed, now_millis: i64) -> Vec<&'a NodeLease> {
        if !self.config.enabled {
            return Vec::new();
        }
        let done = lock(&self.done);
        refreshed
            .dead_with_epochs
            .iter()
            .filter(|dead| {
                // A lease naming no epochs, nor a quorum log, has nothing
                // to take.
                if !dead.names_epochs() {
                    return false;
                }
                let only = self.config.rust_reapers_only;
                let reapers = reapers_for(
                    &dead.node_id,
                    refreshed
                        .live
                        .iter()
                        .filter(|l| !only || crate::read_forward::same_build(l)),
                    self.config.reapers,
                );
                let Some(rank) = reapers.iter().position(|id| *id == self.node_id) else {
                    return false;
                };
                let rank = i64::try_from(rank).unwrap_or(i64::MAX);
                let turn = dead
                    .expires_at_millis
                    .saturating_add(rank.saturating_mul(self.config.stagger_millis));
                now_millis >= turn
                    && !done
                        .get(&dead.node_id)
                        .is_some_and(|attempt| attempt.blocks(dead, now_millis))
            })
            .collect()
    }

    /// Starts a pass over each due dead node on a thread of its own, unless
    /// one is running: a refresh must return to renew the lease.
    pub fn on_refresh(self: &Arc<Self>, refreshed: &Refreshed, now_millis: i64) {
        let due: Vec<NodeLease> = self
            .due(refreshed, now_millis)
            .into_iter()
            .cloned()
            // ALLOC: the dead nodes due, at most the fleet.
            .collect();
        if due.is_empty()
            || self
                .running
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return;
        }
        let me = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("proactive-takeover".to_owned())
            .spawn(move || {
                for dead in &due {
                    me.pass_at(dead, now_millis);
                }
                me.running.store(false, Ordering::Release);
            });
        if spawned.is_err() {
            self.running.store(false, Ordering::Release);
        }
    }

    /// One pass over the shards the log of `dead` names: fence it, then take
    /// each shard whose index still is the one the log names, at most
    /// `max_concurrent` at a time, starting no take past the deadline. The
    /// dead node's epochs are recorded as finished only when every named
    /// shard was taken or skipped.
    pub fn pass(&self, dead: &NodeLease) -> Report {
        self.pass_at(dead, 0)
    }

    /// As [`ProactiveTakeover::pass`], at `now_millis` on the lease clock:
    /// a pass that leaves anything untaken, or cannot read the log, is
    /// tried again no sooner than a stagger on, then twice as long each
    /// time, to 64 staggers, so a log nothing can take costs a bounded
    /// number of requests an hour.
    pub fn pass_at(&self, dead: &NodeLease, now_millis: i64) -> Report {
        let mut report = Report::default();
        let named = match self.named(dead) {
            Ok(named) => named,
            Err(Unread::HeaderRefused) => {
                // Reading it again would be refused again: finished, and
                // every shard it names is taken when a write asks.
                report.header_refused = true;
                // ALLOC: the epochs of one dead node, once.
                lock(&self.done).insert(dead.node_id.clone(), Attempt::Finished(Seen::of(dead)));
                return report;
            }
            Err(Unread::Failed) => {
                self.retry_later(dead, now_millis);
                return report;
            }
        };
        let deadline = Instant::now().checked_add(self.config.pass);
        // ALLOC: the shards the header names that this node can take, at most
        // the shards the dead node held unpublished.
        let mut work = Vec::new();
        // One descriptor read an index the log names, not a shard.
        // ALLOC: one entry an index the header names.
        let mut indices: HashMap<&str, Option<IndexInfo>> = HashMap::new();
        for key in &named {
            report.named = report.named.saturating_add(1);
            let info = key.index_name.as_deref().and_then(|name| {
                indices
                    .entry(name)
                    .or_insert_with(|| self.role.index_info(name))
                    .clone()
            });
            let info = info
                .filter(|info| info.uuid.as_str() == &*key.index_uuid && key.shard < info.shards);
            match info {
                Some(info) => work.push((info, key.shard)),
                None => report.skipped = report.skipped.saturating_add(1),
            }
        }
        for chunk in work.chunks(self.config.max_concurrent.max(1)) {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                report.deferred = report.deferred.saturating_add(chunk.len());
                continue;
            }
            let taken: Vec<Taken> = std::thread::scope(|scope| {
                // ALLOC: one handle a take in the chunk, at most max_concurrent.
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|(info, shard)| {
                        scope.spawn(move || Taken::of(self.role.hold(info, *shard), &dead.node_id))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or(Taken::Failed))
                    // ALLOC: one outcome a take in the chunk.
                    .collect()
            });
            for outcome in taken {
                let count = match outcome {
                    Taken::Held => &mut report.taken,
                    Taken::Elsewhere => &mut report.skipped,
                    Taken::Failed => &mut report.deferred,
                };
                *count = count.saturating_add(1);
            }
        }
        if report.deferred == 0 {
            // ALLOC: the epochs of one dead node, once a finished pass.
            lock(&self.done).insert(dead.node_id.clone(), Attempt::Finished(Seen::of(dead)));
        } else {
            self.retry_later(dead, now_millis);
        }
        report
    }

    /// Records that the pass over `dead` left work, so the next try waits.
    fn retry_later(&self, dead: &NodeLease, now_millis: i64) {
        let base = self.config.stagger_millis.max(1);
        let mut done = lock(&self.done);
        let seen = Seen::of(dead);
        let wait = match done.get(&dead.node_id) {
            Some(Attempt::Retry {
                seen: tried, wait, ..
            }) if *tried == seen => wait.saturating_mul(2).min(base.saturating_mul(BACKOFF_CAP)),
            _ => base,
        };
        // ALLOC: the epochs of one dead node, once a failed pass.
        done.insert(
            dead.node_id.clone(),
            Attempt::Retry {
                seen,
                at: now_millis.saturating_add(wait),
                wait,
            },
        );
    }

    /// Every shard the logs of `dead` name: its S3 log when its lease names
    /// epochs, its quorum log when the lease says it may hold one (its open
    /// epochs closed, a reader kept from before refreshed first).
    fn named(&self, dead: &NodeLease) -> Result<BTreeSet<ShardKey>, Unread> {
        let cap = Some(self.max_header_bytes);
        let of = |log: Arc<NodeLogTakeover>| match log.named_within(cap) {
            Ok(named) => Ok(named),
            Err(TakeoverError::Log(LogError::HeaderTooLarge { .. })) => Err(Unread::HeaderRefused),
            Err(_) => Err(Unread::Failed),
        };
        let mut named = BTreeSet::new();
        if !dead.node_log.is_empty() {
            let Ok(Some(log)) = self.predecessors.of_naming(&dead.node_id, &dead.node_log) else {
                return Err(Unread::Failed);
            };
            named.extend(of(log)?);
        }
        if dead.quorum_log {
            let Ok(Some(log)) = self.predecessors.of_class(&dead.node_id, LogClass::Quorum) else {
                return Err(Unread::Failed);
            };
            log.refresh().map_err(|_| Unread::Failed)?;
            named.extend(of(log)?);
        }
        Ok(named)
    }
}
