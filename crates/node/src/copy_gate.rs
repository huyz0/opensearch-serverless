//! The writer's copy gate (docs/specs/ebs-copy-confirm, part 2c-ii): before
//! a shard's commit is swapped into its register, the holders the rule
//! needs copy its files and confirm, over the commit's key.
//!
//! [`CopyGates`] is the node-wide part (leases, the link to holders, a
//! bound on calls in flight, counters); each publisher gets a [`ShardGate`],
//! which remembers what each holder last confirmed so the next commit sends
//! only the extents it adds.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use oss_cluster::copies::{Confirmation, CopyRule, WriterCopy, enough_with};
use oss_format::{NodeLease, ShardRef};
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, CopyConfirmResponse, CopyFile};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use crate::push_link::Leases;

mod config;
mod cooling;
mod found_none;
mod holder;
mod keep;
mod link;
mod older;
pub(crate) mod plan;
mod rank;
mod release;
mod rule;
mod self_keep;
mod short;
mod slots;
mod sources;
mod spare;
mod taken;
#[cfg(test)]
mod tests;
mod window;

pub use config::{GateConfig, GateStats, Mode};
pub use link::TransportConfirmLink;
pub use rule::{IndexCopies, Shape};
pub use self_keep::{IndexOnDisks, OwnKeep};
pub use short::{MAX_SHORT, ShortNow, UNOPENED};
pub use spare::{IndexSpares, MAX_SPARES};
pub use taken::{STANDBY_DEADLINE, TAKEN_DEADLINE, TakenSeed};
pub use window::CAP;

use holder::Answer;
use plan::Remembered;
use rank::lease_of;
use slots::Slots;
use window::Window;

/// The most confirm calls in flight across the node at once.
pub const MAX_IN_FLIGHT: usize = 64;

/// How long a holder that refused or failed a shard's commit is not asked
/// first for that shard's next commits.
pub const COOLDOWN: Duration = Duration::from_secs(5);

/// A shard's first wait after a short commit; it doubles up to
/// [`BACKOFF_MOST`].
pub const BACKOFF_FIRST: Duration = Duration::from_secs(1);

/// The longest a shard waits after short commits.
pub const BACKOFF_MOST: Duration = Duration::from_secs(30);

/// A confirm call that got no answer a holder gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// No answer came, or it could not be read.
    Lost,
    /// The holder could not read the request: an older one, refusing a
    /// flag it does not know.
    Malformed,
}

/// How a confirm request reaches a holder.
pub trait ConfirmLink: Send + Sync {
    /// Sends `request` to `holder` and waits for its answer until `deadline`.
    ///
    /// # Errors
    ///
    /// [`LinkError`] when no answer came or the holder could not read the
    /// request.
    fn confirm(
        &self,
        holder: &NodeLease,
        request: &CopyConfirmRequest,
        deadline: Instant,
    ) -> Result<CopyConfirmResponse, LinkError>;
}

/// The node-wide part of every shard's gate.
pub struct CopyGates {
    node_id: String,
    base: String,
    leases: Arc<dyn Leases>,
    link: Arc<dyn ConfirmLink>,
    config: Mutex<GateConfig>,
    slots: Slots,
    stats: GateStats,
    rules: rule::Rules,
    own: self_keep::Own,
    shorts: short::Shorts,
    older: older::Older,
    /// Spare asks out across the node, at most [`spare::SPARES_IN_FLIGHT`].
    spares_out: std::sync::atomic::AtomicUsize,
    /// A repair's gates: this node is asked as a holder of a shard on
    /// node disks (rank.rs).
    asks_self: std::sync::atomic::AtomicBool,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl CopyGates {
    /// Gates of node `node_id`, for the cluster's `base`, reading `leases`
    /// and asking holders through `link`, the wall clock in milliseconds.
    #[must_use]
    pub fn new(
        node_id: &str,
        base: &str,
        leases: Arc<dyn Leases>,
        link: Arc<dyn ConfirmLink>,
        config: GateConfig,
    ) -> Arc<Self> {
        Self::with_clock(
            node_id,
            base,
            leases,
            link,
            config,
            Box::new(oss_cluster::placement::now_millis),
        )
    }

    /// [`Self::new`] on `clock`, milliseconds since the epoch as leases
    /// count them.
    #[must_use]
    pub fn with_clock(
        node_id: &str,
        base: &str,
        leases: Arc<dyn Leases>,
        link: Arc<dyn ConfirmLink>,
        config: GateConfig,
        clock: Box<dyn Fn() -> i64 + Send + Sync>,
    ) -> Arc<Self> {
        // ALLOC: once a node.
        Arc::new(Self {
            node_id: node_id.to_owned(),
            base: base.to_owned(),
            leases,
            link,
            config: Mutex::new(config),
            slots: Slots::default(),
            stats: GateStats::default(),
            rules: rule::Rules::default(),
            own: self_keep::Own::default(),
            shorts: short::Shorts::default(),
            older: older::Older::default(),
            spares_out: std::sync::atomic::AtomicUsize::new(0),
            asks_self: std::sync::atomic::AtomicBool::new(false),
            clock,
        })
    }

    /// The gate of one shard's publisher.
    #[must_use]
    pub fn for_shard(self: &Arc<Self>, index: &str, uuid: &str, shard: u32) -> Arc<ShardGate> {
        // ALLOC: one gate a shard publisher.
        Arc::new_cyclic(|me| ShardGate {
            me: Weak::clone(me),
            gates: Arc::clone(self),
            index: index.to_owned(),
            uuid: uuid.to_owned(),
            shard,
            state: Mutex::default(),
            known: Mutex::default(),
            mode: Mutex::default(),
            disks: Mutex::default(),
        })
    }

    /// What the gates did.
    #[must_use]
    pub fn stats(&self) -> &GateStats {
        &self.stats
    }

    /// The settings in force.
    #[must_use]
    pub fn config(&self) -> GateConfig {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts `config` in force: a round under way keeps the one it took. A
    /// shard's readiness check and its round each take their own, so one
    /// change between them may admit a shard under the old rule that its
    /// round then counts under the new. The bound on remembered holders
    /// follows the settings in force.
    pub fn set_config(&self, config: GateConfig) {
        let mut held = self.config.lock().unwrap_or_else(PoisonError::into_inner);
        // Leaving enforce drops what it held back; an index enforcing on its
        // own marks its shards again at their next round.
        if held.mode == Mode::Enforce && config.mode != Mode::Enforce {
            self.clear_short();
        }
        *held = config;
    }
}

/// What a shard's gate keeps between commits.
#[derive(Debug, Default)]
struct State {
    /// What each holder last confirmed in full, least recent first.
    remembered: Vec<(String, Remembered)>,
    /// The nodes a successor named as sources for the commit it opened
    /// from, at most MAX_CONFIRM_SOURCES: let go of after its first
    /// publish, unless asked for it.
    taken_from: Vec<String>,
    /// Holders not asked first until the instant.
    cooling: Vec<(String, Instant)>,
    /// Not ready until the instant; the wait that set it.
    backoff: Option<(Instant, Duration)>,
    /// The commit last asked about and every holder asked for it.
    asked: Option<(plan::Key, Vec<String>)>,
    /// The commit last found enough and the holders that confirmed it.
    confirmed: Option<(plan::Key, Vec<String>)>,
    /// The commit whose round found enough: what lets a shard on node disks
    /// release the nodes it stopped asking (release.rs).
    enough_at: Option<plan::Key>,
    /// Spares with an ask still out, at most the spare count.
    spares: Vec<String>,
    /// What the writer's own copy last kept in full (self_keep.rs).
    own: Option<Remembered>,
    /// The key a take last kept this shard's published commit at.
    taken: Option<plan::Key>,
    /// The last round found no holder with a copy (found_none.rs).
    found_none: bool,
}

/// One shard's gate.
pub struct ShardGate {
    /// This gate, for a spare's ask that outlives the round.
    me: Weak<ShardGate>,
    gates: Arc<CopyGates>,
    index: String,
    uuid: String,
    shard: u32,
    state: Mutex<State>,
    known: rule::Known,
    mode: rule::KnownMode,
    disks: self_keep::KnownDisks,
}

impl ShardGate {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn decide(
        &self,
        (rule, spare): (CopyRule, usize),
        commit: &GateCommit<'_>,
        window: Window,
    ) -> GateVerdict {
        let g = &self.gates;
        let shard = ShardRef {
            index: &self.index,
            uuid: &self.uuid,
            shard: self.shard,
        };
        let Ok(all) = plan::resolve(&g.base, &shard, commit.entries) else {
            return GateVerdict::Short;
        };
        // On node disks, the writer's copy counts once kept, before any ask;
        // while this node drains it is kept as holders' source alone.
        let counted = !self.on_disks() || {
            let Some(counted) = self.keep_own(commit, &all) else {
                return GateVerdict::Short;
            };
            counted
        };
        let writer = if counted {
            WriterCopy::Node(&g.node_id)
        } else {
            WriterCopy::Absent
        };
        self.decide_files(
            rule,
            writer,
            (commit.term, commit.generation),
            &all,
            window,
            spare,
        )
    }

    /// Asks holders to keep the commit at `key` whose extents are `all`,
    /// until they and `writer`'s copy are enough or `window`'s round
    /// deadline passes; each holder is waited for by `window` and the bytes
    /// it is sent.
    fn decide_files(
        &self,
        rule: CopyRule,
        writer: WriterCopy<'_>,
        key: plan::Key,
        all: &Arc<[CopyFile]>,
        window: Window,
        spare: usize,
    ) -> GateVerdict {
        let g = &self.gates;
        let leases = g.leases.current();
        let ranked = self.ranked(rule, writer, &leases, (g.clock)());
        let mut excluded = self.cooling(Instant::now());
        // ALLOC: one entry a holder that confirmed, at most the rule's asked.
        let mut confirmed: Vec<(String, String)> = Vec::new();
        let mut none = found_none::Tally::default();
        self.state().found_none = false;
        for round in 0..2 {
            let ask: Vec<&NodeLease> = self
                .to_ask(rule, writer, &ranked, &excluded, &leases, (g.clock)())
                .into_iter()
                .filter(|n| !confirmed.iter().any(|(c, _)| c == n))
                .filter_map(|n| lease_of(&leases, n))
                // ALLOC: at most the rule's asked holders.
                .collect();
            if ask.is_empty() {
                break;
            }
            self.note_asked(key, ask.iter().map(|l| l.node_id.as_str()));
            if round == 0 {
                self.spares_for(spare, key, (&ranked, &ask, &excluded), &leases, all, window);
            }
            if round > 0 {
                g.stats
                    .substitutes
                    .fetch_add(ask.len() as u64, Ordering::Relaxed);
            }
            let answers = self.ask_all(&ask, key, all, window);
            let mut stale = false;
            for (node, answer) in answers {
                none.note(&answer);
                match answer {
                    Answer::Confirmed(ephemeral) => confirmed.push((node, ephemeral)),
                    Answer::Stale => stale = true,
                    Answer::Refused => {
                        self.cool(&node);
                        excluded.push(node);
                    }
                    Answer::Busy => {
                        g.stats.busy.fetch_add(1, Ordering::Relaxed);
                        excluded.push(node);
                    }
                    Answer::NoSource => {
                        g.stats.no_source.fetch_add(1, Ordering::Relaxed);
                        excluded.push(node);
                    }
                }
            }
            if stale {
                return GateVerdict::Stale;
            }
            if self.enough_now(rule, writer, &confirmed) {
                return self.enough(key, &confirmed);
            }
            if Instant::now() >= window.round {
                break;
            }
        }
        // Nobody left to ask, perhaps nobody at all: the writer's own copy
        // may be enough (a rule of one copy in one zone).
        if self.enough_now(rule, writer, &confirmed) {
            self.enough(key, &confirmed)
        } else {
            self.state().found_none = none.found_none(confirmed.is_empty());
            GateVerdict::Short
        }
    }

    /// Whether the writer and the holders `confirmed` (node, ephemeral id)
    /// make enough copies, counted against the leases as they are now: a
    /// holder replaced while it was asked counts nothing.
    fn enough_now(
        &self,
        rule: CopyRule,
        writer: WriterCopy<'_>,
        confirmed: &[(String, String)],
    ) -> bool {
        let g = &self.gates;
        let now = g.leases.current();
        let counted: Vec<Confirmation<'_>> = confirmed
            .iter()
            .map(|(node, ephemeral)| Confirmation { node, ephemeral })
            // ALLOC: one entry a holder that confirmed.
            .collect();
        enough_with(rule, writer, &counted, &now, (g.clock)())
    }
}

impl CopyGate for ShardGate {
    fn ready(&self) -> bool {
        let g = &self.gates;
        let config = self.config();
        if config.mode != Mode::Enforce {
            // An index that left enforce is no longer held back or shown.
            self.note_round(config.mode, false);
            return true;
        }
        let now = Instant::now();
        if self.state().backoff.is_some_and(|(until, _)| until > now)
            || (self.on_disks() && !self.can_keep_own())
        {
            return false;
        }
        let leases = g.leases.current();
        let at = (g.clock)();
        let writer = if self.on_disks() && self.own_uncounted() {
            WriterCopy::Absent
        } else {
            WriterCopy::Node(&g.node_id)
        };
        let rule = self.rule(&config);
        let ranked = self.ranked(rule, writer, &leases, at);
        let excluded = self.cooling(now);
        let ask = self.to_ask(rule, writer, &ranked, &excluded, &leases, at);
        let would: Vec<Confirmation<'_>> = ask
            .iter()
            .filter_map(|n| lease_of(&leases, n))
            .map(|l| Confirmation {
                node: &l.node_id,
                ephemeral: &l.ephemeral_id,
            })
            // ALLOC: one entry a candidate, at most the rule's asked.
            .collect();
        let feasible = enough_with(rule, writer, &would, &leases, at);
        if !feasible {
            g.stats.infeasible.fetch_add(1, Ordering::Relaxed);
            self.note_unready();
        }
        feasible
    }

    fn confirm(&self, commit: &GateCommit<'_>, budget: Duration) -> GateVerdict {
        let g = &self.gates;
        // One commit's round runs under the settings it started with.
        let config = self.round_config();
        if config.mode == Mode::Off {
            // Not shown short, and no backoff carried to a later enforce.
            self.note_round(Mode::Off, false);
            self.settle(GateVerdict::Enough);
            return GateVerdict::Enough;
        }
        g.stats.commits.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let window = Window::new(
            started,
            budget.min(config.deadline),
            budget.min(CAP),
            config.rate,
        );
        let verdict = self.decide((self.rule(&config), self.spare(&config)), commit, window);
        g.stats.micros.fetch_add(
            u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        let counter = match verdict {
            GateVerdict::Enough => &g.stats.enough,
            GateVerdict::Short => &g.stats.short,
            GateVerdict::Stale => &g.stats.stale,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        self.note_round(config.mode, verdict == GateVerdict::Short);
        if config.mode == Mode::Observe {
            if verdict != GateVerdict::Enough {
                g.stats.observed_short.fetch_add(1, Ordering::Relaxed);
            }
            return GateVerdict::Enough;
        }
        self.settle(verdict);
        verdict
    }

    fn swapped(&self, commit: &GateCommit<'_>) {
        self.release_after((commit.term, commit.generation));
        self.release_own((commit.term, commit.generation));
    }

    fn keeps_own(&self) -> bool {
        self.on_disks()
    }

    fn holders(&self, commit: &GateCommit<'_>) -> Vec<String> {
        self.confirmed_by((commit.term, commit.generation))
    }
}
