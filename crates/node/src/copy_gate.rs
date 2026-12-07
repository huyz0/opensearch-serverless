//! The writer's copy gate (docs/specs/ebs-copy-confirm, part 2c-ii): before
//! a shard's commit is swapped into its register, the holders the rule
//! needs copy its files and confirm, over the commit's key.
//!
//! [`CopyGates`] is the node-wide part (leases, the link to holders, a
//! bound on calls in flight, counters); each publisher gets a [`ShardGate`],
//! which remembers what each holder last confirmed so the next commit sends
//! only the extents it adds.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use oss_cluster::copies::{Confirmation, CopyRule, WriterCopy, enough_with, holders_to_ask_with};
use oss_cluster::placement::{ROLE_SEARCH, ShardKey, readers_for};
use oss_format::{NodeLease, ShardRef};
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, CopyConfirmResponse, CopyFile};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use crate::push_link::Leases;

mod holder;
mod link;
pub(crate) mod plan;
mod slots;
#[cfg(test)]
mod tests;

pub use link::TransportConfirmLink;

use holder::Answer;
use plan::Remembered;
use slots::Slots;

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

/// How many times the rule's most asked holders the ranking keeps.
const RANKED_PER_ASKED: usize = 4;

/// Whether and how a writer asks holders before it publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// No gate: nothing is asked.
    Off,
    /// Holders are asked and answers counted, and the commit is swapped
    /// whatever they answered.
    Observe,
    /// A commit is swapped only when enough holders confirmed it.
    Enforce,
}

/// The gate's settings.
#[derive(Clone, Copy, Debug)]
pub struct GateConfig {
    /// Off, observe or enforce.
    pub mode: Mode,
    /// How many copies, in how many zones.
    pub rule: CopyRule,
    /// The longest one commit's confirmations may take.
    pub deadline: Duration,
}

/// A confirm call that got no answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkError;

/// How a confirm request reaches a holder.
pub trait ConfirmLink: Send + Sync {
    /// Sends `request` to `holder` and waits for its answer until `deadline`.
    ///
    /// # Errors
    ///
    /// [`LinkError`] when no answer came.
    fn confirm(
        &self,
        holder: &NodeLease,
        request: &CopyConfirmRequest,
        deadline: Instant,
    ) -> Result<CopyConfirmResponse, LinkError>;
}

/// What the gates did, since the node started.
#[derive(Debug, Default)]
pub struct GateStats {
    /// Commits asked about.
    pub commits: AtomicU64,
    /// Confirm calls made.
    pub calls: AtomicU64,
    /// Commits with enough copies.
    pub enough: AtomicU64,
    /// Commits short of copies.
    pub short: AtomicU64,
    /// Commits a holder answered stale.
    pub stale: AtomicU64,
    /// Whole lists sent again after `NeedWhole` or mixed processes.
    pub resent_whole: AtomicU64,
    /// Holders not asked because no call slot freed up in time.
    pub busy: AtomicU64,
    /// Holders asked in a second round.
    pub substitutes: AtomicU64,
    /// Readiness checks the fleet could not meet.
    pub infeasible: AtomicU64,
    /// Commits short or stale in observe mode, swapped anyway.
    pub observed_short: AtomicU64,
    /// Microseconds spent confirming, summed.
    pub micros: AtomicU64,
}

/// The node-wide part of every shard's gate.
pub struct CopyGates {
    node_id: String,
    base: String,
    leases: Arc<dyn Leases>,
    link: Arc<dyn ConfirmLink>,
    config: GateConfig,
    slots: Slots,
    stats: GateStats,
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
            config,
            slots: Slots::default(),
            stats: GateStats::default(),
            clock,
        })
    }

    /// The gate of one shard's publisher.
    #[must_use]
    pub fn for_shard(self: &Arc<Self>, index: &str, uuid: &str, shard: u32) -> Arc<ShardGate> {
        // ALLOC: one gate a shard publisher.
        Arc::new(ShardGate {
            gates: Arc::clone(self),
            index: index.to_owned(),
            uuid: uuid.to_owned(),
            shard,
            state: Mutex::default(),
        })
    }

    /// What the gates did.
    #[must_use]
    pub fn stats(&self) -> &GateStats {
        &self.stats
    }

    /// The settings.
    #[must_use]
    pub fn config(&self) -> GateConfig {
        self.config
    }
}

/// What a shard's gate keeps between commits.
#[derive(Debug, Default)]
struct State {
    /// What each holder last confirmed in full, least recent first.
    remembered: Vec<(String, Remembered)>,
    /// Holders not asked first until the instant.
    cooling: Vec<(String, Instant)>,
    /// Not ready until the instant; the wait that set it.
    backoff: Option<(Instant, Duration)>,
}

/// One shard's gate.
pub struct ShardGate {
    gates: Arc<CopyGates>,
    index: String,
    uuid: String,
    shard: u32,
    state: Mutex<State>,
}

fn lease_of<'a>(leases: &'a [NodeLease], node: &str) -> Option<&'a NodeLease> {
    leases.iter().find(|l| l.node_id == node && !l.revoked)
}

impl ShardGate {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The shard's live search nodes other than this one, in placement
    /// order, cut at a few times the most the rule asks; the whole ranking
    /// when the cut and `writer`'s copy span fewer zones than the rule
    /// needs.
    fn ranked<'a>(
        &self,
        writer: WriterCopy<'_>,
        leases: &'a [NodeLease],
        now_millis: i64,
    ) -> Vec<&'a str> {
        let g = &self.gates;
        let key = ShardKey::new(&self.index, i32::try_from(self.shard).unwrap_or(i32::MAX));
        let live = || {
            leases
                .iter()
                .filter(|l| l.node_id != g.node_id && !l.is_expired_at(now_millis))
        };
        let limit = g.config.rule.max_asked().saturating_mul(RANKED_PER_ASKED);
        let cut = readers_for(key, live(), ROLE_SEARCH, limit);
        let (copy, zone) = match writer {
            WriterCopy::Node(node) => (true, lease_of(leases, node).and_then(NodeLease::zone)),
            WriterCopy::Regional => (true, None),
            WriterCopy::Absent => (false, None),
        };
        // ALLOC: one zone a node of the cut, at most the cut.
        let zones: std::collections::BTreeSet<&str> = cut
            .iter()
            .filter_map(|n| lease_of(leases, n).and_then(NodeLease::zone))
            .chain(zone)
            .collect();
        // A writer's copy spans one zone, named or not; the regional copy
        // one apart from every node's.
        let regional = usize::from(writer == WriterCopy::Regional);
        let spanned = zones.len().max(usize::from(copy)).saturating_add(regional);
        if cut.len() < limit || spanned >= g.config.rule.min_zones() {
            return cut;
        }
        readers_for(key, live(), ROLE_SEARCH, leases.len())
    }

    /// The holders cooling down now.
    fn cooling(&self, now: Instant) -> Vec<String> {
        let mut state = self.state();
        state.cooling.retain(|(_, until)| *until > now);
        // ALLOC: at most the holders that refused within the cooldown.
        state.cooling.iter().map(|(n, _)| n.clone()).collect()
    }

    fn cool(&self, node: &str) {
        let until = Instant::now().checked_add(COOLDOWN);
        let mut state = self.state();
        state.cooling.retain(|(n, _)| n != node);
        if let Some(until) = until {
            // ALLOC: one entry a holder refusing within the cooldown, at
            // most the ranking's few.
            state.cooling.push((node.to_owned(), until));
        }
    }

    /// The holders the rule asks over `leases` besides `writer`'s copy,
    /// skipping `excluded`.
    fn to_ask<'a>(
        &self,
        writer: WriterCopy<'_>,
        ranked: &[&'a str],
        excluded: &[String],
        leases: &[NodeLease],
        now_millis: i64,
    ) -> Vec<&'a str> {
        // ALLOC: one name a holder excluded.
        let excluded: Vec<&str> = excluded.iter().map(String::as_str).collect();
        let g = &self.gates;
        holders_to_ask_with(g.config.rule, writer, ranked, &excluded, leases, now_millis)
    }

    fn decide(&self, commit: &GateCommit<'_>, deadline: Instant) -> GateVerdict {
        let g = &self.gates;
        let shard = ShardRef {
            index: &self.index,
            uuid: &self.uuid,
            shard: self.shard,
        };
        let Ok(all) = plan::resolve(&g.base, &shard, commit.entries) else {
            return GateVerdict::Short;
        };
        let writer = WriterCopy::Node(&g.node_id);
        self.decide_files(writer, (commit.term, commit.generation), &all, deadline)
    }

    /// Asks holders to keep the commit at `key` whose extents are `all`,
    /// until they and `writer`'s copy are enough or `deadline` passes.
    fn decide_files(
        &self,
        writer: WriterCopy<'_>,
        key: plan::Key,
        all: &Arc<[CopyFile]>,
        deadline: Instant,
    ) -> GateVerdict {
        let g = &self.gates;
        let leases = g.leases.current();
        let ranked = self.ranked(writer, &leases, (g.clock)());
        let mut excluded = self.cooling(Instant::now());
        // ALLOC: one entry a holder that confirmed, at most the rule's asked.
        let mut confirmed: Vec<(String, String)> = Vec::new();
        for round in 0..2 {
            let ask: Vec<&NodeLease> = self
                .to_ask(writer, &ranked, &excluded, &leases, (g.clock)())
                .into_iter()
                .filter(|n| !confirmed.iter().any(|(c, _)| c == n))
                .filter_map(|n| lease_of(&leases, n))
                // ALLOC: at most the rule's asked holders.
                .collect();
            if ask.is_empty() {
                break;
            }
            if round > 0 {
                g.stats
                    .substitutes
                    .fetch_add(ask.len() as u64, Ordering::Relaxed);
            }
            let answers = self.ask_all(&ask, key, all, deadline);
            let mut stale = false;
            for (node, answer) in answers {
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
                }
            }
            if stale {
                return GateVerdict::Stale;
            }
            if self.enough_now(writer, &confirmed) {
                return GateVerdict::Enough;
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        // Nobody left to ask, perhaps nobody at all: the writer's own copy
        // may be enough (a rule of one copy in one zone).
        if self.enough_now(writer, &confirmed) {
            GateVerdict::Enough
        } else {
            GateVerdict::Short
        }
    }

    /// Whether the writer and the holders `confirmed` (node, ephemeral id)
    /// make enough copies, counted against the leases as they are now: a
    /// holder replaced while it was asked counts nothing.
    fn enough_now(&self, writer: WriterCopy<'_>, confirmed: &[(String, String)]) -> bool {
        let g = &self.gates;
        let now = g.leases.current();
        let counted: Vec<Confirmation<'_>> = confirmed
            .iter()
            .map(|(node, ephemeral)| Confirmation { node, ephemeral })
            // ALLOC: one entry a holder that confirmed.
            .collect();
        enough_with(g.config.rule, writer, &counted, &now, (g.clock)())
    }

    /// Asks holders to keep the commit at `key` whose extents are `files`,
    /// besides `writer`'s copy, within `budget`, whatever the mode and
    /// with no backoff: a drain's ask (docs/specs/ebs-drain).
    pub fn keep(
        &self,
        writer: WriterCopy<'_>,
        key: (u64, u64),
        files: &Arc<[CopyFile]>,
        budget: Duration,
    ) -> GateVerdict {
        let now = Instant::now();
        let deadline = now.checked_add(budget).unwrap_or(now);
        self.decide_files(writer, key, files, deadline)
    }

    /// Settles the shard's backoff after `verdict`.
    fn settle(&self, verdict: GateVerdict) {
        let mut state = self.state();
        if verdict == GateVerdict::Enough {
            state.backoff = None;
            return;
        }
        if verdict == GateVerdict::Short {
            let wait = state.backoff.map_or(BACKOFF_FIRST, |(_, w)| {
                w.saturating_mul(2).min(BACKOFF_MOST)
            });
            state.backoff = Instant::now().checked_add(wait).map(|until| (until, wait));
        }
    }
}

impl CopyGate for ShardGate {
    fn ready(&self) -> bool {
        let g = &self.gates;
        if g.config.mode != Mode::Enforce {
            return true;
        }
        let now = Instant::now();
        if self.state().backoff.is_some_and(|(until, _)| until > now) {
            return false;
        }
        let leases = g.leases.current();
        let at = (g.clock)();
        let writer = WriterCopy::Node(&g.node_id);
        let ranked = self.ranked(writer, &leases, at);
        let excluded = self.cooling(now);
        let ask = self.to_ask(writer, &ranked, &excluded, &leases, at);
        let would: Vec<Confirmation<'_>> = ask
            .iter()
            .filter_map(|n| lease_of(&leases, n))
            .map(|l| Confirmation {
                node: &l.node_id,
                ephemeral: &l.ephemeral_id,
            })
            // ALLOC: one entry a candidate, at most the rule's asked.
            .collect();
        let feasible = enough_with(g.config.rule, writer, &would, &leases, at);
        if !feasible {
            g.stats.infeasible.fetch_add(1, Ordering::Relaxed);
        }
        feasible
    }

    fn confirm(&self, commit: &GateCommit<'_>, budget: Duration) -> GateVerdict {
        let g = &self.gates;
        if g.config.mode == Mode::Off {
            return GateVerdict::Enough;
        }
        g.stats.commits.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let deadline = started
            .checked_add(budget.min(g.config.deadline))
            .unwrap_or(started);
        let verdict = self.decide(commit, deadline);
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
        if g.config.mode == Mode::Observe {
            if verdict != GateVerdict::Enough {
                g.stats.observed_short.fetch_add(1, Ordering::Relaxed);
            }
            return GateVerdict::Enough;
        }
        self.settle(verdict);
        verdict
    }
}
