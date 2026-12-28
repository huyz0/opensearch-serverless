//! Pins: a shard's records kept readable in the log past its publishes,
//! for a caller that reads them since a commit while the shard goes on
//! publishing, such as a split reading a unit's tail into its halves
//! (ADR 0110). The Java's `NodeLogPins`.
//!
//! A pinned shard's publish moves the runs it covers from unpublished to
//! retained: still readable through [`NodeLogCommitter::held_runs`], and
//! still holding their epoch's trim point and deletion back. A pin lapses
//! once its time is up or, beyond the Java, once the log has written its
//! bound of blobs since, so a holder that never lets go grows the log by a
//! bounded amount. Reading a shard whose pin lapsed fails until it is
//! unpinned or pinned again, rather than missing records. Nothing is read
//! or written for a pin.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use oss_format::{OrdinalRange, ShardKey};

use super::{Inner, NodeLogCommitter};

/// The deadline of a pin whose time would pass the clock's range.
const FAR: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

/// A pin, as [`NodeLogCommitter::pin`] gave it: only its holder lets go
/// of it, so a holder whose pin lapsed cannot drop a later one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use = "a pin is let go of with NodeLogCommitter::unpin"]
pub struct PinId(u64);

/// A shard's pin.
#[derive(Clone, Copy, Debug)]
struct Pin {
    /// Which pin it is.
    id: PinId,
    /// When it lapses.
    until: Instant,
    /// The time it was given.
    ttl: Duration,
    /// The log's blob count when it was taken.
    blobs_at: u64,
    /// How many more blobs the log may write before it lapses.
    max_blobs: u64,
}

/// The pins of one committer, under its lock.
#[derive(Debug, Default)]
pub(crate) struct Pins {
    pins: BTreeMap<ShardKey, Pin>,
    /// The id the next pin takes.
    next: u64,
    /// Shards whose pin lapsed and that were neither unpinned nor pinned
    /// again since, with the bound it passed: reading them fails.
    lapsed: BTreeMap<ShardKey, PinLapsed>,
}

/// Why a pinned shard's runs cannot be read: its pin lapsed, so runs it
/// kept may have been let go of, naming the bound it passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinLapsed {
    /// The time it was pinned for passed.
    Time(Duration),
    /// The log wrote more than this many blobs since it was pinned.
    Blobs(u64),
    /// The log keeps no pin: the quorum log.
    Unpinned,
}

impl fmt::Display for PinLapsed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Time(ttl) => write!(
                f,
                "the pin on the shard's node-log records lapsed after its {} ms; records it kept may be gone",
                ttl.as_millis()
            ),
            Self::Blobs(max) => write!(
                f,
                "the pin on the shard's node-log records lapsed once the log wrote more than {max} blobs; records it kept may be gone"
            ),
            Self::Unpinned => f.write_str("the quorum log keeps no pin on a shard's records"),
        }
    }
}

impl std::error::Error for PinLapsed {}

impl NodeLogCommitter {
    /// Pins `shard`'s records: until it is unpinned or lapses, a publish of
    /// the shard keeps the runs it covers readable through
    /// [`NodeLogCommitter::held_runs`], and their epochs are neither trimmed
    /// nor deleted. It holds the runs unpublished now and every later one,
    /// so a caller pins first and then reads the commit it starts from.
    ///
    /// It lapses after `ttl` (a `ttl` past what the clock can hold never
    /// does), or once the log has written more than `max_blobs` blobs
    /// since. `None` when the shard is pinned already, or always on the
    /// quorum log, which no split reads yet.
    pub fn pin(&self, shard: &ShardKey, ttl: Duration, max_blobs: u64) -> Option<PinId> {
        if self.backend.is_quorum() {
            // No split reads the quorum log yet.
            return None;
        }
        let blobs = self.blobs();
        let now = Instant::now();
        let mut inner = self.lock();
        Self::expire_locked(&mut inner, now, blobs);
        if inner.pins.pins.contains_key(shard) {
            return None;
        }
        let id = PinId(inner.pins.next);
        inner.pins.next = inner.pins.next.saturating_add(1);
        let pin = Pin {
            id,
            until: now
                .checked_add(ttl)
                .or_else(|| now.checked_add(FAR))
                .unwrap_or(now),
            ttl,
            blobs_at: blobs,
            max_blobs,
        };
        // ALLOC: one entry a shard being split, a handful.
        inner.pins.pins.insert(shard.clone(), pin);
        // A new pin starts its own reckoning.
        inner.pins.lapsed.remove(shard);
        Some(id)
    }

    /// Lets go of pin `id` of `shard`: what it kept may be trimmed, and the
    /// shard no longer reports a lapse unless it is pinned again. A later
    /// pin of the shard (this one having lapsed) is left as it is.
    pub fn unpin(&self, shard: &ShardKey, id: PinId) {
        let mut inner = self.lock();
        if inner.pins.pins.get(shard).is_some_and(|pin| pin.id == id) {
            Self::drop_pin_locked(&mut inner, shard);
        }
        if !inner.pins.pins.contains_key(shard) {
            inner.pins.lapsed.remove(shard);
        }
    }

    /// Every run of `shard` the log keeps readable, by epoch, oldest first:
    /// what a pin kept after a publish, then what is unpublished.
    ///
    /// # Errors
    ///
    /// [`PinLapsed`] when the shard's pin lapsed.
    pub fn held_runs(
        &self,
        shard: &ShardKey,
    ) -> Result<BTreeMap<u64, Vec<OrdinalRange>>, PinLapsed> {
        if self.backend.is_quorum() {
            return Err(PinLapsed::Unpinned);
        }
        let blobs = self.blobs();
        let mut inner = self.lock();
        Self::expire_locked(&mut inner, Instant::now(), blobs);
        if let Some(lapsed) = inner.pins.lapsed.get(shard) {
            return Err(*lapsed);
        }
        Ok(inner
            .epochs
            .iter()
            .filter_map(|(epoch, state)| {
                // ALLOC: one shard's runs in one epoch, a handful.
                let mut runs: Vec<OrdinalRange> =
                    state.retained.get(shard).cloned().unwrap_or_default();
                runs.extend(state.unpublished.get(shard).into_iter().flatten().copied());
                (!runs.is_empty()).then_some((*epoch, runs))
            })
            // ALLOC: one entry an epoch holding the shard, a handful.
            .collect())
    }

    /// A reader of this node's own log, for the runs [`Self::held_runs`]
    /// names, as `fenced_by`: it fences nothing, and keeps the headers it
    /// reads until dropped. It reads the S3 log; on the quorum log
    /// [`Self::held_runs`] names no run, so nothing asks it.
    #[must_use]
    pub fn own_reader(&self, fenced_by: &str) -> crate::log::NodeLogTakeover {
        // ALLOC: one reader a tail read, no epochs; its header cache holds a header a blob read.
        crate::log::NodeLogTakeover::new(self.store.clone(), Vec::new(), fenced_by, 0)
    }

    /// Lets go of the pins past their time or blob bound, so the log can
    /// trim what they kept: with every lease renewal.
    pub fn expire_pins(&self) {
        let blobs = self.blobs();
        Self::expire_locked(&mut self.lock(), Instant::now(), blobs);
    }

    /// Whether `shard` is pinned now, its pins expired first.
    pub(super) fn pinned_locked(&self, inner: &mut Inner, shard: &ShardKey) -> bool {
        Self::expire_locked(inner, Instant::now(), self.blobs());
        inner.pins.pins.contains_key(shard)
    }

    fn expire_locked(inner: &mut Inner, now: Instant, blobs: u64) {
        let gone: Vec<(ShardKey, PinLapsed)> = inner
            .pins
            .pins
            .iter()
            .filter_map(|(shard, pin)| {
                let bound = if now >= pin.until {
                    PinLapsed::Time(pin.ttl)
                } else if blobs.saturating_sub(pin.blobs_at) > pin.max_blobs {
                    PinLapsed::Blobs(pin.max_blobs)
                } else {
                    return None;
                };
                Some((shard.clone(), bound))
            })
            // ALLOC: the pins that lapsed, a handful.
            .collect();
        for (shard, bound) in gone {
            Self::drop_pin_locked(inner, &shard);
            // ALLOC: one entry a lapsed pin, until it is unpinned.
            inner.pins.lapsed.insert(shard, bound);
        }
    }

    fn drop_pin_locked(inner: &mut Inner, shard: &ShardKey) {
        if inner.pins.pins.remove(shard).is_some() {
            for state in inner.epochs.values_mut() {
                state.retained.remove(shard);
            }
        }
    }
}

/// The part of `runs` below slot `limit`.
pub(super) fn kept_below(runs: &[OrdinalRange], limit: u64) -> Vec<OrdinalRange> {
    runs.iter()
        .filter(|run| run.from < limit)
        .map(|run| OrdinalRange {
            from: run.from,
            to: run.to.min(limit.saturating_sub(1)),
        })
        // ALLOC: one shard's runs in one epoch, a handful.
        .collect()
}
