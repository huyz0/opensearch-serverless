//! What a route node's catalog holds, kept and confirmed by the change
//! stripes, so neither traffic to Java's indices nor traffic to its own
//! reads the catalog once a request.
//!
//! A name read absent or present is kept with the stripe's state from
//! before the read. A later lookup confirms it by the stripe it hashes to,
//! read at most once a window for every name of that stripe: requests
//! scale with the stripes and the window, not with names or requests. A
//! stripe that names a change to it since (a create, recorded while the
//! upstream is set, [`oss_meta::DescriptorStore::bump_creates_while`]; a
//! delete) drops it, and the next lookup reads its register again. An
//! absent name is read again after [`MAX_ABSENT_AGE`] however its stripe
//! reads, so a create no stripe recorded (a restore, a node that had not
//! applied the setting yet) shows within that bound.
//!
//! No lock is held across a read: a stripe is read by one lookup at a time
//! while the others wait for it, and a register is read with nothing held.
//! Register reads are bounded per second ([`Misses::with_reads_per_second`]):
//! past the bound a lookup answers [`Unread::Budget`], and the request is
//! refused rather than placed on a guess.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_meta::{ChangeStripes, STRIPES, Snapshot};

/// The most names kept for each stripe; past it, a stripe is emptied.
pub(crate) const MAX_PER_STRIPE: usize = 4_096;

/// How long an absent name is trusted without a fresh read of its
/// register, whatever its stripe says.
pub(crate) const MAX_ABSENT_AGE: Duration = Duration::from_secs(60);

/// What the catalog says of a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    /// No index or alias has the name.
    Absent,
    /// An index or alias has it, or its register could not be read whole.
    Present,
}

/// Why a name's state is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unread {
    /// This second's register reads are spent.
    Budget,
    /// The register or its stripe could not be read.
    Failed,
}

/// The reads a lookup needs: a name's register, and a stripe.
pub(crate) trait Catalog: Send + Sync {
    /// What `name`'s register holds: one read.
    ///
    /// # Errors
    ///
    /// The register could not be read.
    fn find(&self, name: &str) -> Result<Found, String>;

    /// The stripe `stripe` as it is now: one read.
    ///
    /// # Errors
    ///
    /// The stripe could not be read.
    fn stripe(&self, stripe: usize) -> Result<Snapshot, String>;
}

/// A stripe's state when a name was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    epoch: i64,
    generation: i64,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    found: Found,
    /// The stripe's state the entry was last confirmed from.
    stamp: Stamp,
    /// When its register was read.
    read_at: Instant,
}

#[derive(Default)]
struct Stripe {
    /// The last read of the stripe, and when it was taken.
    view: Option<(Arc<Snapshot>, Instant)>,
    entries: HashMap<String, Entry>,
}

/// A window of register reads.
struct Budget {
    per_second: Arc<AtomicU64>,
    second: Mutex<(Instant, u64)>,
}

/// The names read, confirmed by the change stripes.
pub(crate) struct Misses {
    catalog: Box<dyn Catalog>,
    window: Duration,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    stripes: Vec<Mutex<Stripe>>,
    /// One stripe read at a time a stripe.
    refreshing: Vec<Mutex<()>>,
    budget: Budget,
    /// Register reads made, for tests and stats.
    finds: AtomicU64,
}

impl Misses {
    /// Names read through `catalog`, a stripe read trusted for `window`,
    /// time judged by `now`; register reads unbounded until
    /// [`Misses::with_reads_per_second`].
    pub(crate) fn new(
        catalog: Box<dyn Catalog>,
        window: Duration,
        now: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        let start = now();
        Self {
            catalog,
            window,
            now,
            // ALLOC: one state a stripe, once a node.
            stripes: (0..STRIPES).map(|_| Mutex::default()).collect(),
            // ALLOC: one lock a stripe, once a node.
            refreshing: (0..STRIPES).map(|_| Mutex::default()).collect(),
            budget: Budget {
                per_second: Arc::new(AtomicU64::new(u64::MAX)),
                second: Mutex::new((start, 0)),
            },
            finds: AtomicU64::new(0),
        }
    }

    /// At most `n` register reads a second, as `n` says at each read; past
    /// it a lookup answers "not absent" without reading.
    #[must_use]
    pub(crate) fn with_reads_per_second(mut self, n: Arc<AtomicU64>) -> Self {
        self.budget.per_second = n;
        self
    }

    /// Whether no index or alias has `name`; a name not known is not.
    #[cfg(test)]
    pub(crate) fn absent(&self, name: &str) -> bool {
        self.look(name) == Ok(Found::Absent)
    }

    /// What the catalog holds of `name`, from what is kept when its stripe
    /// confirms it, else from one register read.
    ///
    /// # Errors
    ///
    /// The state is not known: a read failed, or this second's reads are
    /// spent.
    pub(crate) fn look(&self, name: &str) -> Result<Found, Unread> {
        let index = ChangeStripes::stripe_of(name);
        let (Some(slot), Some(refresh)) = (self.stripes.get(index), self.refreshing.get(index))
        else {
            return Err(Unread::Failed);
        };
        let now = (self.now)();
        let view = match self.confirmed(slot, name, now) {
            Ok(found) => return Ok(found),
            Err(Some(view)) => view,
            Err(None) => match self.refresh(slot, refresh, index, now) {
                Some(view) => {
                    if let Ok(found) = self.confirmed(slot, name, now) {
                        return Ok(found);
                    }
                    view
                }
                None => return Err(Unread::Failed),
            },
        };
        if !self.spend(now) {
            return Err(Unread::Budget);
        }
        self.finds.fetch_add(1, Ordering::Relaxed);
        let found = self.catalog.find(name).map_err(|_| Unread::Failed)?;
        let mut stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if stripe.entries.len() >= MAX_PER_STRIPE {
            stripe.entries.clear();
        }
        // ALLOC: one entry a name read, at most MAX_PER_STRIPE a stripe.
        stripe.entries.insert(
            name.to_owned(),
            Entry {
                found,
                stamp: view,
                read_at: now,
            },
        );
        Ok(found)
    }

    /// What is kept of `name`, confirmed by a fresh view of its stripe; or
    /// else the fresh view's stamp to read the register after, or `None`
    /// when the view is stale.
    fn confirmed(
        &self,
        slot: &Mutex<Stripe>,
        name: &str,
        now: Instant,
    ) -> Result<Found, Option<Stamp>> {
        let mut stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((view, at)) = stripe.view.as_ref() else {
            return Err(None);
        };
        if now.saturating_duration_since(*at) >= self.window {
            return Err(None);
        }
        let current = Stamp {
            epoch: view.epoch,
            generation: view.generation,
        };
        let view = Arc::clone(view);
        let Some(entry) = stripe.entries.get_mut(name) else {
            return Err(Some(current));
        };
        let aged = entry.found == Found::Absent
            && now.saturating_duration_since(entry.read_at) >= MAX_ABSENT_AGE;
        if !aged && view.unchanged_since(name, entry.stamp.epoch, entry.stamp.generation) {
            // Later views confirm from this one, so the entry never ages
            // out of the stripe's kept changes.
            entry.stamp = current;
            return Ok(entry.found);
        }
        stripe.entries.remove(name);
        Err(Some(current))
    }

    /// Reads stripe `index` unless another lookup did while this one
    /// waited, and keeps the read: the new view's stamp, or `None` when it
    /// could not be read.
    fn refresh(
        &self,
        slot: &Mutex<Stripe>,
        refresh: &Mutex<()>,
        index: usize,
        now: Instant,
    ) -> Option<Stamp> {
        let _one = refresh.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((view, at)) = stripe.view.as_ref()
                && now.saturating_duration_since(*at) < self.window
            {
                return Some(Stamp {
                    epoch: view.epoch,
                    generation: view.generation,
                });
            }
        }
        let snapshot = self.catalog.stripe(index).ok()?;
        let stamp = Stamp {
            epoch: snapshot.epoch,
            generation: snapshot.generation,
        };
        let mut stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
        // ALLOC: one view a stripe a window.
        stripe.view = Some((Arc::new(snapshot), now));
        Some(stamp)
    }

    /// Takes one register read from this second's budget.
    fn spend(&self, now: Instant) -> bool {
        let mut second = self
            .budget
            .second
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if now.saturating_duration_since(second.0) >= Duration::from_secs(1) {
            *second = (now, 0);
        }
        if second.1 >= self.budget.per_second.load(Ordering::Relaxed) {
            return false;
        }
        second.1 = second.1.saturating_add(1);
        true
    }

    /// Register reads made since this was built.
    #[cfg(test)]
    pub(crate) fn finds(&self) -> u64 {
        self.finds.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
#[path = "misses_tests.rs"]
mod tests;
