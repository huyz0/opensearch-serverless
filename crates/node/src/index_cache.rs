//! What a writer node knows of its indexes, confirmed by the change stripes.
//!
//! A bulk names an index and the node needs its [`IndexInfo`]; reading the
//! descriptor register costs a request a bulk. This keeps what it read and
//! confirms it by reading the stripe the name hashes to, at most once a
//! window for every index of that stripe, so the requests scale with the
//! stripes ([`STRIPES`]) a node touches and the window, not with indexes or
//! bulks. A stripe that names no change to an index since the descriptor
//! was read proves it unchanged ([`Snapshot::unchanged_since`]); otherwise
//! the next lookup reads the descriptor again. An absent name, an alias and
//! a tombstone are never kept, so a create is seen at once; an update or a
//! delete is seen within one window.
//!
//! Every node of a deployment must record descriptor changes in the stripes
//! (`DescriptorStore::record_changes_in`) or a change goes unseen here.
//!
//! Ported from the routing cache and its confirmation in `ServerlessIndexResolver`.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_meta::{ChangeStripes, STRIPES, Snapshot};
use oss_writer::bulk::IndexInfo;

mod watch;

pub use watch::{MAX_HOLD, StripeWatch};

#[cfg(test)]
mod watch_tests;

/// The most indexes kept for each stripe.
const MAX_PER_STRIPE: usize = 8_192;

/// What a lookup found.
pub enum Lookup<T> {
    /// The index, confirmed within the window.
    Hit(T),
    /// Nothing kept: read the descriptor and hand what it says to
    /// [`IndexCache::keep`] with this stamp, which was taken before.
    Miss(Stamp),
    /// The stripe could not be read: read the descriptor and keep nothing.
    Uncached,
}

/// The descriptor data needed by routing and search.
#[derive(Clone)]
pub enum CachedIndex {
    /// Index routing and search options filled by a writer lookup.
    Routing {
        /// Index routing and write options.
        info: IndexInfo,
        /// Configured Lucene effort when the query omits it.
        effort: Option<usize>,
    },
    /// The scalar read by a search without parsing the write mapping.
    Effort {
        /// The index incarnation.
        uuid: String,
        /// Configured Lucene effort when the query omits it.
        effort: Option<usize>,
    },
}

impl CachedIndex {
    fn routing(&self) -> Option<&IndexInfo> {
        match self {
            Self::Routing { info, .. } => Some(info),
            Self::Effort { .. } => None,
        }
    }

    fn effort_for(&self, uuid: &str) -> Option<Option<usize>> {
        let (known, effort) = match self {
            Self::Routing { info, effort } => (&info.uuid, effort),
            Self::Effort { uuid, effort } => (uuid, effort),
        };
        (known == uuid).then_some(*effort)
    }
}

/// The stripe's state just before a descriptor is read: a change after it
/// is a change the read may have missed.
#[derive(Debug, Clone, Copy)]
pub struct Stamp {
    local: u64,
    epoch: i64,
    generation: i64,
    at: Instant,
}

struct Entry {
    index: CachedIndex,
    stamp: Stamp,
}

struct View {
    snapshot: Snapshot,
    at: Instant,
}

#[derive(Default)]
struct Stripe {
    local: u64,
    view: Option<View>,
    entries: HashMap<String, Entry>,
}

/// The indexes a node has read, confirmed by the change stripes.
pub struct IndexCache {
    stripes: ChangeStripes,
    window: Duration,
    now: Box<dyn Fn() -> Instant + Send + Sync>,
    state: Vec<Mutex<Stripe>>,
    #[cfg(feature = "reader")]
    effort_fills: Vec<Mutex<()>>,
    watch: Option<StripeWatch>,
}

impl IndexCache {
    /// A cache that confirms what it keeps through `stripes` and trusts a
    /// confirmation for `window`, judging time by `now`.
    pub fn new(
        stripes: ChangeStripes,
        window: Duration,
        now: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            stripes,
            window,
            now,
            // ALLOC: one state a stripe, once a node.
            state: (0..STRIPES).map(|_| Mutex::default()).collect(),
            // ALLOC: one lock a stripe, once a node.
            #[cfg(feature = "reader")]
            effort_fills: (0..STRIPES).map(|_| Mutex::default()).collect(),
            watch: None,
        }
    }

    /// Confirms stripes through `watch` as well: a stripe read once stays
    /// confirmed while the feed names no change to it, and one the feed
    /// names is read again at the next lookup. Only for stripes on the
    /// store `watch` follows.
    #[must_use]
    pub fn with_watch(mut self, watch: StripeWatch) -> Self {
        self.watch = Some(watch);
        self
    }

    /// Whether the cache confirms stripes through a change feed as well.
    #[must_use]
    pub fn watches(&self) -> bool {
        self.watch.is_some()
    }

    /// Whether the feed named `stripe` after `at`.
    fn named_after(&self, stripe: usize, at: Instant) -> bool {
        self.watch
            .as_ref()
            .is_some_and(|w| w.named_after(stripe, at))
    }

    pub(crate) fn invalidate(&self, name: &str) {
        if let Some(slot) = self.state.get(ChangeStripes::stripe_of(name)) {
            let mut stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
            // Reject fills that raced this local deletion. Other names remain warm.
            stripe.local = stripe.local.wrapping_add(1);
            stripe.entries.remove(name);
        }
    }

    /// The index `name` as kept, however long since it was confirmed: no
    /// request. None when it is not kept.
    pub fn peek(&self, name: &str) -> Option<IndexInfo> {
        let slot = self.state.get(ChangeStripes::stripe_of(name))?;
        let stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
        stripe
            .entries
            .get(name)
            .and_then(|entry| entry.index.routing().cloned())
    }

    /// The index `name` if it is confirmed, else what to read it with.
    pub fn lookup(&self, name: &str) -> Lookup<IndexInfo> {
        self.lookup_with(name, false, |index| index.routing().cloned())
    }

    /// Confirms effort for this index incarnation without cloning routing data.
    pub fn lookup_knn_effort(&self, name: &str, uuid: &str) -> Lookup<Option<Option<usize>>> {
        self.lookup_with(name, true, |index| Some(index.effort_for(uuid)))
    }

    /// Coalesces effort descriptor fills using one lock per stripe.
    #[cfg(feature = "reader")]
    pub(crate) fn lock_effort_fill(&self, name: &str) -> Option<std::sync::MutexGuard<'_, ()>> {
        self.effort_fills
            .get(ChangeStripes::stripe_of(name))
            .map(|lock| lock.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn lookup_with<T>(
        &self,
        name: &str,
        skip_full: bool,
        project: impl FnOnce(&CachedIndex) -> Option<T>,
    ) -> Lookup<T> {
        let Some(slot) = self.state.get(ChangeStripes::stripe_of(name)) else {
            return Lookup::Uncached;
        };
        let mut stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if skip_full && stripe.entries.len() >= MAX_PER_STRIPE && !stripe.entries.contains_key(name)
        {
            return Lookup::Uncached;
        }
        let now = (self.now)();
        let index = ChangeStripes::stripe_of(name);
        if let Some(watch) = &self.watch {
            watch.touch();
        }
        if let Some(entry) = stripe.entries.get(name)
            && now.saturating_duration_since(entry.stamp.at) < self.window
            && !stripe
                .view
                .as_ref()
                .is_some_and(|v| self.named_after(index, v.snapshot.read_started))
        {
            return project(&entry.index).map_or(Lookup::Miss(entry.stamp), Lookup::Hit);
        }
        let Stripe {
            view,
            entries,
            local,
        } = &mut *stripe;
        let Some(mut stamp) = self.refresh(view, name, now) else {
            return Lookup::Uncached;
        };
        stamp.local = *local;
        if let Some(entry) = entries.get_mut(name) {
            let unchanged = view.as_ref().is_some_and(|v| {
                v.snapshot
                    .unchanged_since(name, entry.stamp.epoch, entry.stamp.generation)
            });
            if unchanged {
                // Unchanged through this read: the next confirmation starts
                // from it, so the entry never ages out of the stripe's kept
                // changes.
                entry.stamp = stamp;
                return project(&entry.index).map_or(Lookup::Miss(stamp), Lookup::Hit);
            }
            entries.remove(name);
        }
        Lookup::Miss(stamp)
    }

    /// Keeps `index`, which a read of the descriptor `name` gave after
    /// `stamp` was taken.
    pub fn keep(&self, name: &str, index: &CachedIndex, stamp: Stamp) {
        let Some(slot) = self.state.get(ChangeStripes::stripe_of(name)) else {
            return;
        };
        let mut stripe = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if stamp.local != stripe.local {
            return;
        }
        if stripe.entries.len() >= MAX_PER_STRIPE && !stripe.entries.contains_key(name) {
            return;
        }
        if let CachedIndex::Effort { uuid, effort } = index
            && let Some(entry) = stripe.entries.get_mut(name)
            && entry.stamp.epoch == stamp.epoch
            && entry.stamp.generation == stamp.generation
            && let CachedIndex::Routing { info, effort: kept } = &mut entry.index
            && info.uuid == *uuid
        {
            *kept = *effort;
            entry.stamp = stamp;
            return;
        }
        // ALLOC: one entry an index kept, at most MAX_PER_STRIPE a stripe.
        stripe.entries.insert(
            name.to_owned(),
            Entry {
                index: index.clone(),
                stamp,
            },
        );
    }

    /// Reads the stripe again when the snapshot held is a window old, and
    /// stamps what is held. `None` when it cannot be read.
    fn refresh(&self, held: &mut Option<View>, name: &str, now: Instant) -> Option<Stamp> {
        let index = ChangeStripes::stripe_of(name);
        let named = held
            .as_ref()
            .is_some_and(|v| self.named_after(index, v.snapshot.read_started));
        let mut stale = held
            .as_ref()
            .is_none_or(|v| now.saturating_duration_since(v.at) >= self.window);
        if stale
            && !named
            && let (Some(watch), Some(v)) = (&self.watch, held.as_mut())
            && let Some(confirmed) = watch.confirm(index, v.snapshot.read_started)
            // The watcher keeps real time; the cache's clock may be another.
            && let age = Instant::now().saturating_duration_since(confirmed)
            && age < self.window
            && let Some(at) = now.checked_sub(age)
        {
            // Unchanged to `confirmed` by the feed: aged from there, as
            // from a read.
            v.at = v.at.max(at);
            stale = false;
        }
        if stale || named {
            // One read a stripe a window, shared by every index of it.
            let snapshot = self.stripes.read(ChangeStripes::stripe_of(name)).ok()?;
            *held = Some(View { snapshot, at: now });
        }
        held.as_ref().map(|v| Stamp {
            local: 0,
            epoch: v.snapshot.epoch,
            generation: v.snapshot.generation,
            at: v.at,
        })
    }
}

#[cfg(test)]
#[test]
fn delayed_fill_cannot_restore_a_locally_deleted_descriptor() {
    use oss_blob::BlobStore;
    let store = std::sync::Arc::new(oss_blob::Emulator::new(1 << 20, 13));
    let cache = IndexCache::new(
        ChangeStripes::new(store.clone(), "").unwrap(),
        Duration::from_secs(60),
        Box::new(Instant::now),
    );
    let miss = || match cache.lookup_knn_effort("logs", "old") {
        Lookup::Miss(stamp) => stamp,
        _ => panic!("unexpected hit after deletion"),
    };
    let stale = miss();
    let before = store.meter().total();
    let fill = |uuid: &str, stamp| {
        cache.keep(
            "logs",
            &CachedIndex::Effort {
                uuid: uuid.into(),
                effort: Some(13),
            },
            stamp,
        )
    };
    cache.invalidate("logs");
    fill("old", stale);
    fill("new", miss());
    fill("old", stale);
    assert!(matches!(
        cache.lookup_knn_effort("logs", "new"),
        Lookup::Hit(Some(Some(13)))
    ));
    assert_eq!(store.meter().total(), before);
}
