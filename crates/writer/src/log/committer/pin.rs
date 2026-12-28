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
//!
//! A holder that reads the shard's records as they come, such as a
//! migration's tail, advances its pin past what it read
//! ([`NodeLogCommitter::advance_pin`]): those runs are let go of, and the
//! bounds count again from there, so they bound the gap between two reads
//! rather than the pin's whole life.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use oss_format::{OrdinalRange, ShardKey, trim_below};

use super::{Inner, NodeLogCommitter, Position};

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
    /// How far its holder has read: a publish keeps nothing at or below
    /// it.
    read: Option<Position>,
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
    /// The shard holds no pin of this holder's: it lapsed and the shard was
    /// pinned again since, or the holder let go of it.
    Replaced,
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
            Self::Replaced => f.write_str(
                "the shard no longer holds this pin on its node-log records: it lapsed and the shard was pinned again, or it was let go of; records it kept may be gone",
            ),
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
    /// does), or once the log has written more than `max_blobs` blobs,
    /// counted since it was taken or last advanced
    /// ([`Self::advance_pin`]). `None` when the shard is pinned already, or always on the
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
            read: None,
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
        Ok(Self::held_locked(&inner, shard))
    }

    /// The runs of `shard` the log keeps readable, under the lock.
    fn held_locked(inner: &Inner, shard: &ShardKey) -> BTreeMap<u64, Vec<OrdinalRange>> {
        inner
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
            .collect()
    }

    /// [`Self::held_runs`] for the holder of pin `id`: fails as well when
    /// the shard no longer holds that pin, so a holder whose pin lapsed and
    /// was taken again by another never reads the other's runs as its own.
    ///
    /// # Errors
    ///
    /// [`PinLapsed`] when the pin lapsed, [`PinLapsed::Replaced`] when the
    /// shard holds another pin or none.
    pub fn pinned_runs(
        &self,
        shard: &ShardKey,
        id: PinId,
    ) -> Result<BTreeMap<u64, Vec<OrdinalRange>>, PinLapsed> {
        if self.backend.is_quorum() {
            return Err(PinLapsed::Unpinned);
        }
        let blobs = self.blobs();
        let mut inner = self.lock();
        Self::expire_locked(&mut inner, Instant::now(), blobs);
        Self::current_locked(&inner, shard, id)?;
        Ok(Self::held_locked(&inner, shard))
    }

    /// Advances pin `id` of `shard` past `read`, where its holder has read
    /// the shard's records through: the runs it kept at or below `read` are
    /// let go of, a later publish keeps none at or below it, and its time
    /// and blob bounds count again from now. Unpublished runs are left as
    /// they are. With `read` `None` nothing is let go of, and the bounds
    /// still count again.
    ///
    /// # Errors
    ///
    /// [`PinLapsed`] when the pin lapsed (an advance never revives one),
    /// [`PinLapsed::Replaced`] when the shard holds another pin or none.
    pub fn advance_pin(
        &self,
        shard: &ShardKey,
        id: PinId,
        read: Option<Position>,
    ) -> Result<(), PinLapsed> {
        if self.backend.is_quorum() {
            return Err(PinLapsed::Unpinned);
        }
        let blobs = self.blobs();
        let now = Instant::now();
        let mut inner = self.lock();
        Self::expire_locked(&mut inner, now, blobs);
        Self::current_locked(&inner, shard, id)?;
        if let Some(pin) = inner.pins.pins.get_mut(shard) {
            pin.until = now
                .checked_add(pin.ttl)
                .or_else(|| now.checked_add(FAR))
                .unwrap_or(now);
            pin.blobs_at = blobs;
            pin.read = pin.read.max(read);
        }
        if let Some(read) = read {
            for (epoch, state) in inner.epochs.range_mut(..=read.epoch) {
                let Some(runs) = state.retained.get(shard) else {
                    continue;
                };
                let left = if *epoch < read.epoch {
                    // ALLOC: empty, allocates nothing.
                    Vec::new()
                } else {
                    trim_below(runs, read.ordinal.saturating_add(1))
                };
                if left.is_empty() {
                    state.retained.remove(shard);
                } else {
                    state.retained.insert(shard.clone(), left);
                }
            }
        }
        Ok(())
    }

    /// Whether `id` is `shard`'s pin now, its pins expired already: the
    /// bound it lapsed on when it lapsed and nothing pinned it since.
    fn current_locked(inner: &Inner, shard: &ShardKey, id: PinId) -> Result<(), PinLapsed> {
        match inner.pins.pins.get(shard) {
            Some(pin) if pin.id == id => Ok(()),
            Some(_) => Err(PinLapsed::Replaced),
            None => Err(inner
                .pins
                .lapsed
                .get(shard)
                .copied()
                .unwrap_or(PinLapsed::Replaced)),
        }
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

    /// Whether `shard` is pinned now, its pins expired first, and how far
    /// its holder read: `None` when it is not pinned.
    pub(super) fn pinned_locked(
        &self,
        inner: &mut Inner,
        shard: &ShardKey,
    ) -> Option<Option<Position>> {
        Self::expire_locked(inner, Instant::now(), self.blobs());
        inner.pins.pins.get(shard).map(|pin| pin.read)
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

/// The part of `runs` of `epoch` above `read`: what a holder that read
/// through `read` has yet to read.
pub(super) fn unread(
    runs: Vec<OrdinalRange>,
    epoch: u64,
    read: Option<Position>,
) -> Vec<OrdinalRange> {
    match read {
        // ALLOC: empty, allocates nothing.
        Some(read) if epoch < read.epoch => Vec::new(),
        Some(read) if epoch == read.epoch => trim_below(&runs, read.ordinal.saturating_add(1)),
        _ => runs,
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
