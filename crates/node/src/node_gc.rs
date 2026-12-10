//! Per-node GC (docs/specs/ebs-node-gc): a running holder lets go of the
//! held shards of deleted indexes, and takes the lines of shards it no
//! longer holds off its holdings record.
//!
//! A delete reaches the holder through the change stripes. Each pass reads
//! only the stripes its held index names hash to (at most 16 GETs; none
//! while it holds nothing) and looks up (one descriptor GET an index) only
//! the names a stripe shows changed since its mark, every name of a stripe
//! whose changes since then were dropped or that has no mark, and every
//! name newly held since the last pass. A stripe's mark moves only once
//! every candidate of it was looked up and either let go or found live. A
//! pending delete whose descriptor is still live is looked up again on a
//! backoff, since its applied entry may never come.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_meta::{ChangeStripes, Snapshot};
use oss_types::settings::Source;

use crate::ebs_drain::Looks;

mod stats;
pub use stats::GcStats;

/// The most indexes one pass looks up; the rest wait for the next pass,
/// their stripes' marks held.
pub const MAX_LOOKUPS: usize = 64;

/// The longest a pending delete with a live descriptor waits before it is
/// looked up again.
pub const MAX_BACKOFF: Duration = Duration::from_secs(86_400);

/// The shortest interval between passes; a smaller setting is read as it.
pub const MIN_INTERVAL: Duration = Duration::from_secs(10);

/// The interval `serverless.copies.gc.interval_millis` sets, `None` when
/// off; a refused value reads as the default.
#[must_use]
pub fn interval(source: &dyn Source) -> Option<Duration> {
    use crate::copies_setting::GC_INTERVAL_MILLIS;
    let millis = GC_INTERVAL_MILLIS
        .get(source)
        .unwrap_or_else(|_| GC_INTERVAL_MILLIS.default());
    (millis > 0).then(|| Duration::from_millis(millis.unsigned_abs()))
}

/// One held shard: its name and its index's when known.
pub type HeldShard = (String, Option<Arc<str>>);

/// Reads a change stripe.
pub trait Stripes: Send + Sync {
    /// Stripe `stripe` now: one request.
    ///
    /// # Errors
    ///
    /// The read failed.
    fn read(&self, stripe: usize) -> Result<Snapshot, String>;
}

impl Stripes for ChangeStripes {
    fn read(&self, stripe: usize) -> Result<Snapshot, String> {
        Self::read(self, stripe).map_err(|e| e.to_string())
    }
}

/// Looks up held shards' indexes afresh.
pub trait Lookups: Send + Sync {
    /// What `held` stand at now: one descriptor read an index.
    fn looks(&self, held: &[HeldShard]) -> Looks;
}

impl Lookups for crate::ebs_drain::DrainCommits {
    fn looks(&self, held: &[HeldShard]) -> Looks {
        Self::looks(self, held)
    }
}

/// The holder's copies.
pub trait Held: Send + Sync {
    /// Every held shard.
    fn held_shards(&self) -> Vec<HeldShard>;
    /// Lets `shard` go unless answered at or after `looked`.
    fn release_untouched_since(&self, shard: &str, looked: Instant) -> bool;
    /// Whether `shard` has pins or is being answered.
    fn holds(&self, shard: &str) -> bool;
}

impl Held for crate::local_copy::LocalCopies {
    fn held_shards(&self) -> Vec<HeldShard> {
        Self::held_shards(self)
    }

    fn release_untouched_since(&self, shard: &str, looked: Instant) -> bool {
        Self::release_untouched_since(self, shard, looked)
    }

    fn holds(&self, shard: &str) -> bool {
        Self::holds(self, shard)
    }
}

/// The node's holdings record.
pub trait Record: Send + Sync {
    /// Removes the lines of shards `held` says are not held; about how
    /// many it removed.
    ///
    /// # Errors
    ///
    /// The record could not be written.
    fn prune(&self, held: &dyn Fn(&str) -> bool) -> Result<usize, String>;
}

impl Record for oss_cluster::holdings::Holdings {
    fn prune(&self, held: &dyn Fn(&str) -> bool) -> Result<usize, String> {
        Self::prune(self, held).map_err(|e| e.to_string())
    }
}

/// A stripe's epoch and generation when last resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Mark {
    epoch: i64,
    generation: i64,
}

/// A pending delete found live: when to look again, and how long the next
/// wait is.
#[derive(Clone, Copy, Debug)]
struct Backoff {
    due: Instant,
    step: Duration,
}

#[derive(Default)]
struct State {
    marks: HashMap<usize, Mark>,
    /// Names resolved while their stripe's mark is held, with the stripe's
    /// snapshot they were resolved at: looked up again only on a change
    /// since then, so look-ups past the cap move on.
    done: HashMap<String, Mark>,
    known: BTreeSet<String>,
    backoff: HashMap<String, Backoff>,
    last: Option<Instant>,
}

/// A holder's GC.
pub struct Watch {
    stripes: Box<dyn Stripes>,
    lookups: Box<dyn Lookups>,
    held: Arc<dyn Held>,
    record: Arc<dyn Record>,
    state: Mutex<State>,
    stats: GcStats,
}

/// The index names of `held` with their shards, and the unnamed count.
fn by_name(held: Vec<HeldShard>) -> (BTreeMap<String, Vec<HeldShard>>, u64) {
    // ALLOC: one entry an index held, at most the shards held.
    let mut names: BTreeMap<String, Vec<HeldShard>> = BTreeMap::new();
    let mut unnamed = 0u64;
    for (shard, index) in held {
        match index.as_deref() {
            // ALLOC: as above.
            Some(name) => names
                .entry(name.to_owned())
                .or_default()
                .push((shard, index)),
            None => unnamed = unnamed.saturating_add(1),
        }
    }
    (names, unnamed)
}

/// Whether `snap` cannot be compared with `mark`: another epoch, a
/// generation gone back, or changes since the mark dropped.
fn dropped_since(mark: Mark, snap: &Snapshot) -> bool {
    mark.epoch != snap.epoch
        || snap.generation < mark.generation
        || snap.oldest_kept > mark.generation.saturating_add(1)
}

impl Watch {
    /// A GC over these seams.
    #[must_use]
    pub fn new(
        stripes: Box<dyn Stripes>,
        lookups: Box<dyn Lookups>,
        held: Arc<dyn Held>,
        record: Arc<dyn Record>,
    ) -> Self {
        Self {
            stripes,
            lookups,
            held,
            record,
            state: Mutex::default(),
            stats: GcStats::default(),
        }
    }

    /// What the GC has done.
    #[must_use]
    pub fn stats(&self) -> &GcStats {
        &self.stats
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes the marks of the stripes the held names hash to, with no
    /// look-up: run before the start's own look-up of every held index, so
    /// a delete after that look-up began is seen at the first pass. A
    /// stripe whose read fails has no mark, and every held name of it is
    /// looked up at the first pass.
    pub fn mark(&self) {
        let (names, _) = by_name(self.held.held_shards());
        let mut state = self.state();
        // ALLOC: one entry a stripe touched, at most the stripes.
        let stripes: BTreeSet<usize> = names.keys().map(|n| ChangeStripes::stripe_of(n)).collect();
        for stripe in stripes {
            self.stats.stripe_reads.fetch_add(1, Relaxed);
            match self.stripes.read(stripe) {
                Ok(snap) => {
                    state.marks.insert(
                        stripe,
                        Mark {
                            epoch: snap.epoch,
                            generation: snap.generation,
                        },
                    );
                }
                Err(_) => {
                    self.stats.stripe_failures.fetch_add(1, Relaxed);
                }
            }
        }
        state.known = names.into_keys().collect();
        // The start's look-up follows: the first pass waits an interval.
        state.last = Some(Instant::now());
    }

    /// Runs a pass at `now` when `interval` (none: off) has passed since
    /// the last one, or since [`Watch::mark`]; whether it ran. With no
    /// mark, the first tick runs one.
    pub fn tick(&self, interval: Option<Duration>, now: Instant) -> bool {
        let Some(interval) = interval.map(|i| i.max(MIN_INTERVAL)) else {
            return false;
        };
        {
            let mut state = self.state();
            if state
                .last
                .is_some_and(|at| now.saturating_duration_since(at) < interval)
            {
                return false;
            }
            state.last = Some(now);
        }
        self.pass(now, interval);
        true
    }

    /// One pass at `now`; `step` is the first wait of a pending delete
    /// found live.
    pub fn pass(&self, now: Instant, step: Duration) {
        self.stats.passes.fetch_add(1, Relaxed);
        let (names, unnamed) = by_name(self.held.held_shards());
        self.stats.unnamed.store(unnamed, Relaxed);
        if !names.is_empty() {
            self.look(&names, now, step);
        }
        match self.record.prune(&|shard| self.held.holds(shard)) {
            Ok(n) => {
                self.stats
                    .lines_removed
                    .fetch_add(u64::try_from(n).unwrap_or(u64::MAX), Relaxed);
            }
            Err(_) => {
                self.stats.prune_failures.fetch_add(1, Relaxed);
            }
        }
    }

    /// Reads the stripes `names` hash to, looks up the candidates and lets
    /// go of the shards of gone indexes.
    ///
    /// The state lock is held across the reads: passes and the marks run
    /// on one thread at a time.
    fn look(&self, names: &BTreeMap<String, Vec<HeldShard>>, now: Instant, step: Duration) {
        let mut state = self.state();
        let mut found_dropped = false;
        // ALLOC: one entry a stripe touched, at most the stripes.
        let mut stripes: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        for name in names.keys() {
            // ALLOC: one name an index held, as above.
            stripes
                .entry(ChangeStripes::stripe_of(name))
                .or_default()
                .push(name);
        }
        // ALLOC: one snapshot a stripe read, at most the stripes.
        let mut snaps: BTreeMap<usize, Snapshot> = BTreeMap::new();
        // ALLOC: one stripe a hold, at most the stripes.
        let mut held_marks: BTreeSet<usize> = BTreeSet::new();
        // ALLOC: one name a candidate, at most the indexes held.
        let mut chosen: Vec<&str> = Vec::new();
        for (stripe, in_stripe) in &stripes {
            self.stats.stripe_reads.fetch_add(1, Relaxed);
            let snap = match self.stripes.read(*stripe) {
                Ok(snap) => snap,
                Err(_) => {
                    self.stats.stripe_failures.fetch_add(1, Relaxed);
                    held_marks.insert(*stripe);
                    continue;
                }
            };
            let mark = state.marks.get(stripe).copied();
            let all = mark.is_none_or(|m| dropped_since(m, &snap));
            found_dropped |= all && mark.is_some();
            for name in in_stripe {
                let since = |m: Mark| {
                    dropped_since(m, &snap)
                        || snap.changed.get(*name).is_some_and(|g| *g > m.generation)
                };
                // A pending delete with no backoff yet (pending already at
                // the marks) is due now.
                let due = snap.pending.contains(*name)
                    && state.backoff.get(*name).is_none_or(|b| now >= b.due);
                let named = snap.changed.contains_key(*name) || snap.pending.contains(*name);
                let candidate = match state.done.get(*name) {
                    Some(at) => since(*at),
                    None => {
                        all || mark.is_some_and(since) || (!state.known.contains(*name) && named)
                    }
                };
                if candidate || due {
                    chosen.push(name);
                }
            }
            snaps.insert(*stripe, snap);
        }
        if found_dropped {
            self.stats.dropped.fetch_add(1, Relaxed);
        }
        if chosen.len() > MAX_LOOKUPS {
            for name in &chosen[MAX_LOOKUPS..] {
                held_marks.insert(ChangeStripes::stripe_of(name));
            }
            chosen.truncate(MAX_LOOKUPS);
        }
        let looked = Instant::now();
        let shards: Vec<HeldShard> = chosen
            .iter()
            .flat_map(|name| names.get(*name).into_iter().flatten().cloned())
            // ALLOC: one entry a shard of a candidate, at most the shards held.
            .collect();
        let looks = if shards.is_empty() {
            Looks::default()
        } else {
            self.stats
                .lookups
                .fetch_add(u64::try_from(chosen.len()).unwrap_or(u64::MAX), Relaxed);
            self.lookups.looks(&shards)
        };
        let name_of = |shard: &str| {
            shards
                .iter()
                .find(|(s, _)| s == shard)
                .and_then(|(_, index)| index.clone())
        };
        // ALLOC: one name an index unresolved, at most the candidates.
        let mut unresolved: BTreeSet<Arc<str>> = BTreeSet::new();
        for shard in &looks.failed {
            if let Some(name) = name_of(shard) {
                unresolved.insert(name);
            }
        }
        self.stats
            .lookup_failures
            .fetch_add(u64::try_from(unresolved.len()).unwrap_or(u64::MAX), Relaxed);
        // ALLOC: one name an index gone, at most the candidates.
        let mut gone: BTreeSet<Arc<str>> = BTreeSet::new();
        for shard in &looks.gone {
            let name = name_of(shard);
            if let Some(name) = &name {
                gone.insert(Arc::clone(name));
            }
            if self.held.release_untouched_since(shard, looked) {
                self.stats.released.fetch_add(1, Relaxed);
            } else {
                self.stats.kept.fetch_add(1, Relaxed);
                if let Some(name) = name {
                    unresolved.insert(name);
                }
            }
        }
        for name in &unresolved {
            held_marks.insert(ChangeStripes::stripe_of(name));
        }
        for name in &chosen {
            let stripe = ChangeStripes::stripe_of(name);
            let pending = snaps
                .get(&stripe)
                .is_some_and(|s| s.pending.contains(*name));
            let live =
                !gone.iter().any(|g| &**g == *name) && !unresolved.iter().any(|u| &**u == *name);
            if pending && live {
                let next = state
                    .backoff
                    .get(*name)
                    .map_or(step, |b| b.step.saturating_mul(2).min(MAX_BACKOFF));
                // ALLOC: one entry a pending delete found live, at most
                // the indexes held.
                state.backoff.insert(
                    (*name).to_owned(),
                    Backoff {
                        due: now.checked_add(next).unwrap_or(now),
                        step: next,
                    },
                );
            } else if !pending || !live {
                state.backoff.remove(*name);
            }
            if live && let Some(snap) = snaps.get(&stripe) {
                // ALLOC: one entry a name resolved, at most the indexes held.
                state.done.insert(
                    (*name).to_owned(),
                    Mark {
                        epoch: snap.epoch,
                        generation: snap.generation,
                    },
                );
            }
        }
        state.backoff.retain(|name, _| names.contains_key(name));
        for (stripe, snap) in &snaps {
            if !held_marks.contains(stripe) {
                state
                    .done
                    .retain(|name, _| ChangeStripes::stripe_of(name) != *stripe);
                state.marks.insert(
                    *stripe,
                    Mark {
                        epoch: snap.epoch,
                        generation: snap.generation,
                    },
                );
            }
        }
        state.done.retain(|name, _| names.contains_key(name));
        // A name of a stripe left unresolved stays new until it is looked at.
        let before = std::mem::take(&mut state.known);
        state.known = names
            .keys()
            .filter(|n| {
                !held_marks.contains(&ChangeStripes::stripe_of(n)) || before.contains(n.as_str())
            })
            .cloned()
            // ALLOC: one name an index held, at most the indexes held.
            .collect();
    }
}

#[cfg(test)]
#[path = "node_gc_tests.rs"]
mod tests;
