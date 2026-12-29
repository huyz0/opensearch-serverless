//! Writes for a unit a split retired, re-planned onto its halves here.
//!
//! Once a split's layout switch lands, senders still route by the layout
//! they read, up to one change-stripe window old. For that window and a
//! margin, a group for the retired unit that reaches this node, or that
//! waited on the unit's hold, is split item by item by the new layout and
//! applied to the halves, which this node holds. After it, such a group
//! opens the unit and is refused: its layout is no longer live, and the
//! sender reads the descriptor again.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_cluster::routing::{Split, routing_hash};
use oss_writer::bulk::{IndexInfo, ItemResult, Planned};

use super::super::{WriterRole, lock, now_millis};

/// Items of a group with their places in it.
type Numbered<'a> = Vec<(usize, Planned<'a>)>;

/// The retired units whose writes are re-planned here, by index uuid and
/// unit, each until a time in milliseconds.
#[derive(Default)]
pub(in super::super) struct Forwards {
    by_unit: Mutex<HashMap<(String, u32), (Split, u64)>>,
    /// Whether a split ever forwarded here: until one has, a write takes
    /// no lock to find out.
    any: AtomicBool,
    /// The units a split here is moving now, its parent and its halves:
    /// hibernation, hand-back and eviction leave them be.
    moving: Mutex<HashSet<(String, u32)>>,
    /// What starts a split of a unit past its size.
    pub(in super::super) trigger: super::trigger::Trigger,
    /// Cut-over migrations' sources, whose writes their targets may take.
    pub(in super::super) guards: super::super::migrate::guard::Guards,
    /// The migrations running here, told when their record changed.
    pub(in super::super) nudges: super::super::migrate::nudge::Nudges,
    /// The follower shards whose follow steps landed here.
    pub(in super::super) followed: super::super::migrate::followed::Followed,
}

/// The units of one split marked as moving, unmarked when dropped.
pub(super) struct Moving<'a> {
    forwards: &'a Forwards,
    keys: [(String, u32); 3],
}

impl Drop for Moving<'_> {
    fn drop(&mut self) {
        let mut moving = lock(&self.forwards.moving);
        for key in &self.keys {
            moving.remove(key);
        }
    }
}

impl Forwards {
    /// Re-plans writes for the unit `split` retired, of index `uuid`, until
    /// `until` (milliseconds); expired entries go first.
    pub(super) fn add(&self, uuid: &str, split: Split, until: u64) {
        let now = now_millis();
        let mut by_unit = lock(&self.by_unit);
        by_unit.retain(|_, (_, end)| *end > now);
        // ALLOC: one entry a split this node made, for its window.
        by_unit.insert((uuid.to_owned(), split.retired.id), (split, until));
        self.any.store(true, Ordering::Release);
    }

    /// Marks `split`'s parent and halves of index `uuid` as moving, until
    /// the answer drops.
    pub(super) fn moving(&self, uuid: &str, split: &Split) -> Moving<'_> {
        // ALLOC: three keys a split.
        let keys = [split.retired.id, split.left.id, split.right.id].map(|u| (uuid.to_owned(), u));
        lock(&self.moving).extend(keys.iter().cloned());
        Moving {
            forwards: self,
            keys,
        }
    }

    /// Whether a split here is moving `unit` of `uuid` now.
    pub(in super::super) fn is_moving(&self, uuid: &str, unit: u32) -> bool {
        let moving = lock(&self.moving);
        // ALLOC: one key, only while a split runs.
        !moving.is_empty() && moving.contains(&(uuid.to_owned(), unit))
    }

    /// The split whose halves take writes for `unit` of `uuid` now.
    pub(in super::super) fn get(&self, uuid: &str, unit: u32) -> Option<Split> {
        // No lock on a write while this node has never split.
        if !self.any.load(Ordering::Acquire) {
            return None;
        }
        let by_unit = lock(&self.by_unit);
        if by_unit.is_empty() {
            return None;
        }
        // ALLOC: one key, only while a split's window is open.
        let (split, until) = by_unit.get(&(uuid.to_owned(), unit))?;
        (*until > now_millis()).then_some(*split)
    }
}

impl WriterRole {
    /// Applies `group`, routed to the unit `split` retired, to the halves
    /// the new layout routes each item to, and answers its items in order.
    pub(in super::super) fn apply_split(
        &self,
        index: &IndexInfo,
        split: Split,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        let (left, right): (Numbered<'_>, Numbered<'_>) =
            group.iter().copied().enumerate().partition(|(_, item)| {
                let value = item.op.action.routing.as_deref().unwrap_or(item.id);
                split.left.covers(routing_hash(value))
            });
        // ALLOC: one answer an item of a group racing a split.
        let mut answers: Vec<Option<ItemResult>> = group.iter().map(|_| None).collect();
        for (half, items) in [(split.left.id, left), (split.right.id, right)] {
            if items.is_empty() {
                continue;
            }
            // ALLOC: the half's items, at most the group.
            let planned: Vec<Planned<'_>> = items.iter().map(|(_, item)| *item).collect();
            let results = self.apply_group(index, half, &planned);
            for ((at, _), result) in items.iter().zip(results) {
                if let Some(slot) = answers.get_mut(*at) {
                    *slot = Some(result);
                }
            }
        }
        // A group's answer holds one result an item, so every slot is filled.
        answers.into_iter().flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use oss_cluster::routing::{ShardMode, UnitLayout};

    use super::Forwards;

    #[test]
    fn a_split_marks_its_parent_and_halves_moving_until_it_ends() {
        let split = UnitLayout::initial(ShardMode::Adaptive, 1)
            .expect("layout")
            .plan_split(0)
            .expect("plan");
        let forwards = Forwards::default();
        let moving = forwards.moving("u1", &split);
        for unit in [0, split.left.id, split.right.id] {
            assert!(forwards.is_moving("u1", unit));
        }
        assert!(!forwards.is_moving("u2", 0), "another index");
        drop(moving);
        assert!(!forwards.is_moving("u1", 0));
    }

    #[test]
    fn a_forward_holds_until_its_time_and_none_before_any() {
        let split = UnitLayout::initial(ShardMode::Adaptive, 1)
            .expect("layout")
            .plan_split(0)
            .expect("plan");
        let forwards = Forwards::default();
        assert!(forwards.get("u1", 0).is_none());
        forwards.add("u1", split, u64::MAX);
        assert_eq!(forwards.get("u1", 0), Some(split));
        assert!(forwards.get("u1", split.left.id).is_none());
        forwards.add("u2", split, 0);
        assert!(forwards.get("u2", 0).is_none(), "expired");
    }
}
