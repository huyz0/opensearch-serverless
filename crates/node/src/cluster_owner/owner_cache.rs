//! The owner of each shard under one placement view, computed once.
//!
//! Rendezvous placement hashes every live writer for each lookup, which
//! costs about 80 ns a member. A view (the lease slice a refresh published)
//! does not change until the next refresh, so the answer for a shard is kept
//! until the view, or the set of departed processes, changes.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use oss_format::NodeLease;
use oss_writer::bulk::Owner;

/// Locks a lookup spreads over, so bulks on many threads rarely meet.
const LOCKS: usize = 16;

/// The most entries one lock holds; a full one is emptied.
const PER_LOCK: usize = 4096;

#[derive(Default)]
struct Slot {
    entries: usize,
    // ALLOC: at most PER_LOCK owners, emptied when full.
    by_index: HashMap<String, HashMap<u32, Owner>>,
}

/// What is known under one view.
struct Cached {
    view: Arc<[NodeLease]>,
    marks: u64,
    slots: [Mutex<Slot>; LOCKS],
}

/// The owners of shards under the latest placement view.
#[derive(Default)]
pub(super) struct OwnerCache {
    current: RwLock<Option<Arc<Cached>>>,
}

impl OwnerCache {
    /// The owner of `shard` of `index` under `view` and `marks`, kept from
    /// an earlier lookup or made by `place`. `marks` is read before `view`
    /// and before `place` runs, so a departure that lands meanwhile makes
    /// the next lookup start again.
    pub(super) fn owner(
        &self,
        view: &Arc<[NodeLease]>,
        marks: u64,
        (index, shard): (&str, u32),
        place: impl FnOnce() -> Owner,
    ) -> Owner {
        let cached = self.under(view, marks);
        let slot = &cached.slots[slot_of(index, shard)];
        if let Some(owner) = slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .by_index
            .get(index)
            .and_then(|shards| shards.get(&shard))
        {
            return owner.clone();
        }
        let owner = place();
        let mut slot = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.entries >= PER_LOCK {
            *slot = Slot::default();
        }
        // ALLOC: one entry a shard, bounded by PER_LOCK a lock.
        let fresh = slot
            .by_index
            .entry(index.to_owned())
            .or_default()
            .insert(shard, owner.clone())
            .is_none();
        slot.entries = slot.entries.saturating_add(usize::from(fresh));
        owner
    }

    /// Forgets everything: a peer refused a write as not the owner.
    pub(super) fn clear(&self) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// The entries for `view` and `marks`, starting empty ones when either
    /// differs from the last.
    fn under(&self, view: &Arc<[NodeLease]>, marks: u64) -> Arc<Cached> {
        if let Some(held) = self
            .current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|c| Arc::ptr_eq(&c.view, view) && c.marks == marks)
        {
            return Arc::clone(held);
        }
        // ALLOC: one cache a view, dropped at the next.
        let fresh = Arc::new(Cached {
            view: Arc::clone(view),
            marks,
            slots: std::array::from_fn(|_| Mutex::new(Slot::default())),
        });
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&fresh));
        fresh
    }
}

fn slot_of(index: &str, shard: u32) -> usize {
    let mut h = DefaultHasher::new();
    index.hash(&mut h);
    shard.hash(&mut h);
    usize::try_from(h.finish())
        .unwrap_or(0)
        .checked_rem(LOCKS)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    fn view() -> Arc<[NodeLease]> {
        Arc::from(Vec::new())
    }

    // docs/specs/owner-cache AC-2
    #[test]
    fn a_second_lookup_in_one_view_is_not_computed_again() {
        let (cache, v, runs) = (OwnerCache::default(), view(), Cell::new(0));
        let place = || {
            runs.set(runs.get() + 1);
            Owner::Node("n2".to_owned())
        };
        assert_eq!(
            cache.owner(&v, 0, ("logs", 3), place),
            Owner::Node("n2".into())
        );
        assert_eq!(
            cache.owner(&v, 0, ("logs", 3), place),
            Owner::Node("n2".into())
        );
        assert_eq!(runs.get(), 1);
        // A new view, a new mark and a clear each start again; another shard is its own entry.
        cache.owner(&view(), 0, ("logs", 3), place);
        cache.owner(&v, 1, ("logs", 3), place);
        cache.clear();
        cache.owner(&v, 1, ("logs", 3), place);
        cache.owner(&v, 1, ("logs", 4), place);
        assert_eq!(runs.get(), 5);
    }

    // AC-5
    #[test]
    fn no_lock_holds_more_than_its_bound() {
        let (cache, v) = (OwnerCache::default(), view());
        for shard in 0..u32::try_from(PER_LOCK * LOCKS * 3).unwrap() {
            cache.owner(&v, 0, ("logs", shard), || Owner::Local);
        }
        let held = cache.under(&v, 0);
        for slot in &held.slots {
            assert!(slot.lock().unwrap().entries <= PER_LOCK);
        }
    }
}
