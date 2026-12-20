//! The shards a writer's gates find short of copies now
//! (docs/specs/ebs-settings): what node stats show and the lease names.
//!
//! A shard is short when its last round under `enforce` ended short, until a
//! round ends with enough or the writer lets the shard go; or when its
//! readiness check found the fleet cannot meet its rule, for [`UNOPENED`]
//! after the check (a shard that never opens is not shown for ever; a write
//! that keeps coming checks again).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::{CopyGates, Mode, ShardGate};

/// How long a shard that could not open is shown short after its check.
pub const UNOPENED: Duration = Duration::from_secs(120);

/// The most shards kept short at once; past it, more are not kept and the
/// count says it is capped.
pub const MAX_SHORT: usize = 4_096;

/// A short shard's index name; for one that could not open, when it stops
/// being shown; and whether its index enforces on its own
/// (docs/specs/ebs-opt-in), so it is shown whatever the cluster's mode.
type Held = (String, Option<Instant>, bool);

/// What a writer's gates find short: by index uuid and shard, the index's
/// name and, for a shard that could not open, when it stops being shown.
#[derive(Default)]
pub(super) struct Shorts {
    set: Mutex<BTreeMap<(String, u32), Held>>,
    /// Set when a short shard found the set full, until it next empties.
    full: std::sync::atomic::AtomicBool,
}

/// The short shards at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShortNow {
    /// How many shards are short.
    pub shards: usize,
    /// Up to the asked number of `index[shard]` names, in uuid order.
    pub names: Vec<String>,
    /// Up to the asked number of distinct index uuids, in order.
    pub uuids: Vec<String>,
    /// Whether the set was full: more shards may be short than counted.
    pub capped: bool,
}

impl CopyGates {
    /// The shards short now: their count, up to `names` of their names and
    /// up to `uuids` of their indices' uuids.
    #[must_use]
    pub fn short_now(&self, names: usize, uuids: usize) -> ShortNow {
        use std::sync::atomic::Ordering::Relaxed;
        // Only `enforce` holds commits back: under another cluster mode only
        // shards whose index enforces on its own are shown.
        let every = self.config().mode == Mode::Enforce;
        let now = Instant::now();
        let mut set = self
            .shorts
            .set
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        set.retain(|_, (_, until, _)| until.is_none_or(|u| u > now));
        if set.is_empty() {
            self.shorts.full.store(false, Relaxed);
        }
        let mut found = ShortNow {
            capped: self.shorts.full.load(Relaxed),
            ..ShortNow::default()
        };
        for ((uuid, shard), (index, _, own)) in set.iter() {
            if !every && !own {
                continue;
            }
            found.shards = found.shards.saturating_add(1);
            if found.names.len() < names {
                // ALLOC: at most `names` names, bounded by the caller.
                found.names.push(format!("{index}[{shard}]"));
            }
            if found.uuids.len() < uuids && found.uuids.last() != Some(uuid) {
                // ALLOC: at most `uuids` uuids, bounded by the caller.
                found.uuids.push(uuid.clone());
            }
        }
        found
    }

    /// What the lease says of the shards short now: `None` when none; the
    /// uuids only when every one fits (none when more indices, or a full
    /// set, leave some unnamed).
    #[must_use]
    pub fn lease_short(&self) -> Option<oss_format::CopiesShort> {
        let now = self.short_now(0, oss_format::MAX_SHORT_UUIDS.saturating_add(1));
        if now.shards == 0 {
            return None;
        }
        let named = !now.capped && now.uuids.len() <= oss_format::MAX_SHORT_UUIDS;
        Some(oss_format::CopiesShort {
            shards: u32::try_from(now.shards).unwrap_or(u32::MAX),
            uuids: if named { now.uuids } else { Vec::new() },
        })
    }

    /// Whether some shard is short now, or was found unable to open within
    /// the last check's window: what node stats are for.
    #[must_use]
    pub fn any_short(&self) -> bool {
        !self
            .shorts
            .set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    /// Lets shard `shard` of index `uuid` go: it is no longer shown short.
    pub fn forget_short(&self, uuid: &str, shard: u32) {
        let mut set = self
            .shorts
            .set
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if set.is_empty() {
            return;
        }
        // ALLOC: one key to look the shard up, on a shard's open or release
        // while some shard is short.
        set.remove(&(uuid.to_owned(), shard));
    }

    /// Forgets every short shard: the gate left `enforce`.
    pub(super) fn clear_short(&self) {
        let mut set = self
            .shorts
            .set
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        set.clear();
        self.shorts
            .full
            .store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

impl ShardGate {
    /// Notes a round's end under `mode`: short or not. Only `enforce` counts:
    /// a round under another mode clears the shard.
    pub(super) fn note_round(&self, mode: Mode, short: bool) {
        self.mark(mode == Mode::Enforce && short, None);
    }

    /// Notes a readiness check that found the fleet cannot meet the rule.
    pub(super) fn note_unready(&self) {
        self.mark(true, Instant::now().checked_add(UNOPENED));
    }

    /// Notes a readiness check whose shard is shown until `until`.
    #[cfg(test)]
    pub(super) fn mark_until(&self, until: Instant) {
        self.mark(true, Some(until));
    }

    fn mark(&self, short: bool, until: Option<Instant>) {
        let mut set = self
            .gates
            .shorts
            .set
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !short && set.is_empty() {
            return;
        }
        // ALLOC: one key a round or check while some shard is short, or a
        // shard found short.
        let key = (self.uuid.clone(), self.shard);
        if !short {
            set.remove(&key);
            return;
        }
        if let Some(held) = set.get_mut(&key) {
            // A round's short outlasts a readiness check's.
            held.1 = held.1.and(until);
            held.2 = self.enforces_on_its_own();
            return;
        }
        if set.len() >= MAX_SHORT {
            let now = Instant::now();
            set.retain(|_, (_, until, _)| until.is_none_or(|u| u > now));
        }
        if set.len() < MAX_SHORT {
            // ALLOC: one entry a short shard, at most MAX_SHORT.
            set.insert(key, (self.index.clone(), until, self.enforces_on_its_own()));
        } else {
            self.gates
                .shorts
                .full
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// The most short shard names node stats show.
pub const STATS_NAMES: usize = 32;

impl CopyGates {
    /// The `serverless_copies` section of node stats, as JSON: the gate's
    /// counters and the shards short now.
    #[must_use]
    pub fn stats_json(&self) -> String {
        use std::fmt::Write as _;
        use std::sync::atomic::Ordering::Relaxed;
        let s = &self.stats;
        let short = self.short_now(STATS_NAMES, 0);
        // ALLOC: one section a stats call, bounded by STATS_NAMES names.
        let mut out = String::with_capacity(512);
        // A write to a String cannot fail.
        let _ = write!(
            out,
            "{{\"mode\":\"{}\",\"commits\":{},\"calls\":{},\"enough\":{},\"short\":{},\"stale\":{},\
             \"resent_whole\":{},\"busy\":{},\"substitutes\":{},\"infeasible\":{},\
             \"observed_short\":{},\"released\":{},\"spares\":{},\"spares_confirmed\":{},\"spares_skipped\":{},\
             \"own_kept\":{},\"own_refused\":{},\"own_released\":{},\"own_uncounted\":{},\"taken_kept\":{},\"taken_refused\":{},\"claims\":{},\"standby_kept\":{},\"standby_refused\":{},\
             \"no_source\":{},\
             \"confirm_time_in_millis\":{},\"short_shards\":{},\
             \"short_shards_capped\":{},\"short_names\":[",
            match self.config().mode {
                Mode::Off => "off",
                Mode::Observe => "observe",
                Mode::Enforce => "enforce",
            },
            s.commits.load(Relaxed),
            s.calls.load(Relaxed),
            s.enough.load(Relaxed),
            s.short.load(Relaxed),
            s.stale.load(Relaxed),
            s.resent_whole.load(Relaxed),
            s.busy.load(Relaxed),
            s.substitutes.load(Relaxed),
            s.infeasible.load(Relaxed),
            s.observed_short.load(Relaxed),
            s.released.load(Relaxed),
            s.spares.load(Relaxed),
            s.spares_confirmed.load(Relaxed),
            s.spares_skipped.load(Relaxed),
            s.own_kept.load(Relaxed),
            s.own_refused.load(Relaxed),
            s.own_released.load(Relaxed),
            s.own_uncounted.load(Relaxed),
            s.taken_kept.load(Relaxed),
            s.taken_refused.load(Relaxed),
            s.claims.load(Relaxed),
            s.standby_kept.load(Relaxed),
            s.standby_refused.load(Relaxed),
            s.no_source.load(Relaxed),
            s.micros.load(Relaxed) / 1_000,
            short.shards,
            short.capped,
        );
        for (i, name) in short.names.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let mut quoted = Vec::new();
            // A write to a Vec cannot fail.
            let _ = oss_rest::write_json_str(&mut quoted, name);
            out.push_str(&String::from_utf8_lossy(&quoted));
        }
        out.push_str("]}");
        out
    }
}
