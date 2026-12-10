//! Which extents the shards opened on this node name, so the copies know
//! which held extents are garbage (named by no shard) and which shard to
//! give up first when the disk bound is full (the one opened longest ago).
//!
//! Bounded in named extents: past the bound the shards named longest ago
//! are forgotten, and their extents no other shard names are let go. Each
//! blob key is kept once, shared by every shard that names it.
//!
//! A held shard's pins (EBS mode) are named here too, under
//! [`held_name`]: never forgotten to stay within the bound or to make room,
//! never cut short (a pin set that does not fit is refused), and at most a
//! share of the bound in all.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

/// One named extent: its blob key (shared), offset and length.
pub(super) type Run = (Arc<str>, u64, u64);

/// The name a held shard's pins go under: no shard name holds a NUL, so
/// none collides with it.
pub(super) fn held_name(shard: &str) -> String {
    // ALLOC: one name a held shard's request, a shard name and a prefix.
    format!("\0held {shard}")
}

/// Whether `name` is a held shard's pins.
fn is_held(name: &str) -> bool {
    name.starts_with('\0')
}

/// The extents each shard's latest open commit names, how many shards name
/// each, and the shards in the order they were last named.
pub(super) struct Named {
    /// By shard: when it was last named, and its extents.
    shards: HashMap<String, (u64, Vec<Run>)>,
    /// The shards by when they were last named, oldest first.
    order: BTreeMap<u64, String>,
    /// By blob key, then `(offset, len)`: how many shards name the extent.
    refs: HashMap<Arc<str>, BTreeMap<(u64, u64), u32>>,
    /// The same for the held shards' pins alone: what the scrub reads.
    pinned: HashMap<Arc<str>, BTreeMap<(u64, u64), u32>>,
    /// Extents the shards name, counted once a shard.
    count: usize,
    /// Of `count`, those the held shards' pins name.
    held: usize,
    /// The most extents named at once.
    max: usize,
    seq: u64,
}

impl Default for Named {
    fn default() -> Self {
        Self::new(usize::MAX)
    }
}

impl Named {
    /// Nothing named yet, with at most `max` extents named at once.
    pub(super) fn new(max: usize) -> Self {
        Self {
            shards: HashMap::new(),
            order: BTreeMap::new(),
            refs: HashMap::new(),
            pinned: HashMap::new(),
            count: 0,
            held: 0,
            max,
            seq: 0,
        }
    }

    /// Records `extents` `(key, offset, len)` as what `shard` names now:
    /// at most `max` of them, the rest no more than the index could hold;
    /// none forgets the shard. Returns the extents no shard names any more:
    /// those its previous commit named and this one does not, and those of
    /// the shards named longest ago that were forgotten to stay within the
    /// bound.
    pub(super) fn name(&mut self, shard: &str, extents: &[(&str, u64, u64)]) -> Vec<Run> {
        // The pins are never forgotten: a reader gets what they leave.
        let room = self.max.saturating_sub(self.held);
        let extents = extents.get(..room).unwrap_or(extents);
        self.put(shard, extents)
    }

    /// Records `extents` as what held shard `name` ([`held_name`]) pins
    /// now, all of them, as [`Named::name`] does otherwise; `None`, with
    /// nothing changed, when the pins of every held shard would then pass
    /// `cap` extents.
    pub(super) fn pin(
        &mut self,
        name: &str,
        extents: &[(&str, u64, u64)],
        cap: usize,
    ) -> Option<Vec<Run>> {
        let old = self.of(name).len();
        let held = self.held.saturating_sub(old).saturating_add(extents.len());
        if held > cap.min(self.max) {
            return None;
        }
        Some(self.put(name, extents))
    }

    fn put(&mut self, shard: &str, extents: &[(&str, u64, u64)]) -> Vec<Run> {
        self.seq = self.seq.saturating_add(1);
        if extents.is_empty() {
            return self.forget(shard).unwrap_or_default();
        }
        // ALLOC: one entry an extent the shard names, bounded by `max`.
        let mut runs = Vec::with_capacity(extents.len());
        for &(key, offset, len) in extents {
            let key = self.intern(key);
            // ALLOC: one entry an extent named, bounded by `max`.
            let count = self
                .refs
                .entry(Arc::clone(&key))
                .or_default()
                .entry((offset, len))
                .or_insert(0);
            *count = count.saturating_add(1);
            runs.push((key, offset, len));
        }
        self.count = self.count.saturating_add(runs.len());
        if is_held(shard) {
            self.held = self.held.saturating_add(runs.len());
            for (key, offset, len) in &runs {
                // ALLOC: one entry a pinned extent, bounded by `max`.
                let count = self
                    .pinned
                    .entry(Arc::clone(key))
                    .or_default()
                    .entry((*offset, *len))
                    .or_insert(0);
                *count = count.saturating_add(1);
            }
        }
        // ALLOC: one shard name and its place in the order, bounded by `max`
        // shards with an extent each.
        let previous = self.shards.insert(shard.to_owned(), (self.seq, runs));
        self.order.insert(self.seq, shard.to_owned());
        let mut unnamed = match previous {
            Some((seq, old)) => {
                self.order.remove(&seq);
                self.count = self.count.saturating_sub(old.len());
                if is_held(shard) {
                    self.held = self.held.saturating_sub(old.len());
                    self.unpin(&old);
                }
                self.unref(old)
            }
            None => Vec::new(),
        };
        while self.count > self.max {
            let Some(more) = self.forget_oldest(shard) else {
                break;
            };
            unnamed.extend(more);
        }
        unnamed
    }

    /// Forgets the shard named longest ago other than `keep` and the held
    /// shards' pins. Returns the
    /// extents no shard names any more, or `None` when there is no such
    /// shard.
    pub(super) fn forget_oldest(&mut self, keep: &str) -> Option<Vec<Run>> {
        let seq = self
            .order
            .iter()
            .find(|(_, name)| name.as_str() != keep && !is_held(name))
            .map(|(seq, _)| *seq)?;
        let name = self.order.get(&seq)?.clone();
        self.forget(&name)
    }

    /// Forgets `shard`; returns the extents no shard names any more, or
    /// `None` when it was not named.
    fn forget(&mut self, shard: &str) -> Option<Vec<Run>> {
        let (seq, runs) = self.shards.remove(shard)?;
        self.order.remove(&seq);
        self.count = self.count.saturating_sub(runs.len());
        if is_held(shard) {
            self.held = self.held.saturating_sub(runs.len());
            self.unpin(&runs);
        }
        Some(self.unref(runs))
    }

    /// Whether some named extent of `key` lies within `len` bytes from
    /// `offset`.
    pub(super) fn uses(&self, key: &str, offset: u64, len: u64) -> bool {
        let end = offset.saturating_add(len);
        self.refs.get(key).is_some_and(|runs| {
            runs.range((offset, 0)..=(end, u64::MAX))
                .any(|(&(o, l), _)| o.saturating_add(l) <= end)
        })
    }

    /// The extents `shard` names, as `(key, offset, len)`.
    pub(super) fn of(&self, shard: &str) -> &[Run] {
        self.shards.get(shard).map_or(&[], |(_, runs)| runs)
    }

    /// The bytes of the extents `shard` names that no other shard names:
    /// what forgetting it lets go of.
    pub(super) fn own_bytes(&self, shard: &str) -> u64 {
        self.of(shard)
            .iter()
            .filter(|(key, offset, len)| {
                self.refs
                    .get(&**key)
                    .and_then(|runs| runs.get(&(*offset, *len)))
                    .is_some_and(|count| *count == 1)
            })
            .fold(0, |sum, run| sum.saturating_add(run.2))
    }

    /// The shared copy of `key`, taken from the extents named already.
    pub(super) fn intern(&self, key: &str) -> Arc<str> {
        self.refs
            .get_key_value(key)
            .map_or_else(|| Arc::from(key), |(k, _)| Arc::clone(k))
    }

    /// The extents held shards pin wholly within `len` bytes from `offset`
    /// of `key`, `(offset, len)`, each once; empty ones left out.
    pub(super) fn pinned_in(&self, key: &str, offset: u64, len: u64) -> BTreeSet<(u64, u64)> {
        let end = offset.saturating_add(len);
        self.pinned.get(key).map_or_else(BTreeSet::new, |runs| {
            runs.range((offset, 0)..(end, 0))
                .map(|(run, _)| *run)
                .filter(|&(o, l)| l > 0 && o.saturating_add(l) <= end)
                // ALLOC: one entry a pinned file in the range, at most its files.
                .collect()
        })
    }

    /// Drops one pin reference to each of `runs`.
    fn unpin(&mut self, runs: &[Run]) {
        for (key, offset, len) in runs {
            let Some(by_key) = self.pinned.get_mut(&**key) else {
                continue;
            };
            match by_key.get_mut(&(*offset, *len)) {
                Some(count) if *count > 1 => *count = count.saturating_sub(1),
                Some(_) => {
                    by_key.remove(&(*offset, *len));
                }
                None => {}
            }
            if by_key.is_empty() {
                self.pinned.remove(&**key);
            }
        }
    }

    /// Drops one reference to each of `runs`; returns those left with none.
    fn unref(&mut self, runs: Vec<Run>) -> Vec<Run> {
        runs.into_iter()
            .filter(|(key, offset, len)| {
                let Some(by_key) = self.refs.get_mut(&**key) else {
                    return false;
                };
                let gone = match by_key.get_mut(&(*offset, *len)) {
                    Some(count) if *count > 1 => {
                        *count = count.saturating_sub(1);
                        false
                    }
                    Some(_) => {
                        by_key.remove(&(*offset, *len));
                        true
                    }
                    None => false,
                };
                if by_key.is_empty() {
                    self.refs.remove(&**key);
                }
                gone
            })
            .collect()
    }

    /// How many shards are remembered.
    #[cfg(test)]
    pub(super) fn shards(&self) -> usize {
        self.shards.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(runs: &[Run]) -> Vec<(&str, u64, u64)> {
        runs.iter().map(|(k, o, l)| (&**k, *o, *l)).collect()
    }

    // docs/specs/ebs-scrub: the scrub reads the pins' own index by key.
    #[test]
    fn the_pins_index_names_what_held_shards_pin_and_nothing_a_reader_names() {
        let mut named = Named::new(100);
        let held = held_name("i/0");
        named.name("r/0", &[("p", 0, 10), ("p", 10, 5)]);
        assert!(named.pinned_in("p", 0, 100).is_empty(), "a reader's");
        named.pin(&held, &[("p", 0, 10), ("p", 20, 5), ("q", 0, 1)], 100);
        named.pin(&held_name("k/0"), &[("p", 0, 10)], 100);
        assert_eq!(
            named.pinned_in("p", 0, 25),
            BTreeSet::from([(0, 10), (20, 5)])
        );
        assert_eq!(
            named.pinned_in("p", 0, 24),
            BTreeSet::from([(0, 10)]),
            "wholly inside only"
        );
        assert_eq!(
            named.pinned_in("p", 1, 30),
            BTreeSet::from([(20, 5)]),
            "one starting before the range left out"
        );
        named.pin(&held_name("z/0"), &[("e", 4, 0)], 100);
        assert!(
            named.pinned_in("e", 0, 10).is_empty(),
            "an empty one left out"
        );
        named.pin(&held_name("z/0"), &[], 100);
        // A newer pinned set, then the shard let go: only what is left.
        named.pin(&held, &[("p", 20, 5)], 100);
        assert_eq!(
            named.pinned_in("p", 0, 25),
            BTreeSet::from([(0, 10), (20, 5)]),
            "the other shard still pins (0, 10)"
        );
        named.pin(&held_name("k/0"), &[], 100);
        assert_eq!(named.pinned_in("p", 0, 25), BTreeSet::from([(20, 5)]));
        named.pin(&held, &[], 100);
        assert!(named.pinned_in("p", 0, 100).is_empty());
        assert!(named.pinned_in("q", 0, 1).is_empty());
        assert!(named.pinned.is_empty(), "no entry left behind");
    }

    #[test]
    fn a_newer_commit_lets_go_of_what_only_the_old_one_named() {
        let mut named = Named::new(100);
        assert!(named.name("i/0", &[("p", 0, 10), ("s", 0, 5)]).is_empty());
        assert!(named.name("i/1", &[("p", 0, 10)]).is_empty());
        let gone = named.name("i/0", &[("p", 0, 10), ("t", 0, 5)]);
        assert_eq!(keys(&gone), [("s", 0, 5)], "p is still named by both");
        assert!(named.uses("p", 0, 10) && named.uses("t", 0, 100));
        assert!(!named.uses("s", 0, 5) && !named.uses("p", 1, 10) && !named.uses("p", 0, 9));
        assert_eq!(keys(named.of("i/0")), [("p", 0, 10), ("t", 0, 5)]);
        assert!(named.of("none").is_empty());
        assert!(
            Arc::ptr_eq(&named.of("i/0")[0].0, &named.of("i/1")[0].0),
            "one key"
        );
    }

    #[test]
    fn the_oldest_shard_but_the_kept_one_is_forgotten_first() {
        let mut named = Named::new(100);
        named.name("a", &[("x", 0, 1), ("shared", 0, 1)]);
        named.name("b", &[("y", 0, 1), ("shared", 0, 1)]);
        assert_eq!(keys(&named.forget_oldest("a").unwrap()), [("y", 0, 1)]);
        assert_eq!(
            keys(&named.forget_oldest("none").unwrap()),
            [("x", 0, 1), ("shared", 0, 1)]
        );
        assert!(named.forget_oldest("none").is_none());
        named.name("c", &[("z", 0, 1)]);
        assert!(named.forget_oldest("c").is_none());
        assert_eq!(
            keys(&named.name("c", &[])),
            [("z", 0, 1)],
            "nothing named forgets it"
        );
        assert_eq!(named.shards(), 0);
    }

    #[test]
    fn pins_are_never_forgotten_nor_cut_and_stay_within_their_cap() {
        let mut named = Named::new(4);
        let pins = held_name("i/0");
        assert!(
            named
                .pin(&pins, &[("p", 0, 1), ("p", 1, 1)], 3)
                .unwrap()
                .is_empty()
        );
        named.name("reader", &[("r", 0, 1), ("p", 0, 1)]);
        assert!(named.forget_oldest("none").is_some(), "the reader goes");
        assert!(named.forget_oldest("none").is_none(), "the pins stay");
        assert!(
            named
                .pin(&held_name("i/1"), &[("q", 0, 1), ("q", 1, 1)], 3)
                .is_none(),
            "past the cap"
        );
        assert_eq!(
            keys(named.of(&pins)),
            [("p", 0, 1), ("p", 1, 1)],
            "nothing changed"
        );
        // A reader past the bound forgets readers, never pins.
        named.name("big", &[("b", 0, 1), ("b", 1, 1), ("b", 2, 1)]);
        named.name("next", &[("n", 0, 1)]);
        assert_eq!(named.of(&pins).len(), 2);
        assert!(named.of("big").is_empty() && named.of("next").len() == 1);
        // Re-pinning counts only the change; nothing pinned forgets the pins.
        assert!(
            named
                .pin(&pins, &[("p", 0, 1), ("p", 1, 1), ("p", 2, 1)], 3)
                .is_some()
        );
        assert_eq!(keys(&named.pin(&pins, &[], 3).unwrap()).len(), 3);
        assert!(
            named
                .pin(&held_name("i/1"), &[("q", 0, 1), ("q", 1, 1)], 3)
                .is_some()
        );
        assert!(!is_held("i/0") && is_held(&pins));
    }

    #[test]
    fn a_reader_gets_what_the_pins_leave_of_the_bound() {
        let mut named = Named::new(4);
        named
            .pin(&held_name("i/0"), &[("p", 0, 1), ("p", 1, 1)], 3)
            .unwrap();
        named.name("r", &[("r", 0, 1), ("r", 1, 1), ("r", 2, 1), ("r", 3, 1)]);
        assert_eq!(named.of("r").len(), 2);
        assert!(named.count <= named.max);
    }

    #[test]
    fn past_the_bound_the_shards_named_longest_ago_are_forgotten() {
        let mut named = Named::new(3);
        named.name("first", &[("f", 0, 1)]);
        named.name("second", &[("g", 0, 1)]);
        named.name("first", &[("f", 0, 1)]);
        let gone = named.name("third", &[("h", 0, 1), ("h", 5, 1)]);
        assert_eq!(keys(&gone), [("g", 0, 1)], "second was named longest ago");
        assert_eq!(named.shards(), 2);
        // One commit past the bound names only as many as it holds.
        let gone = named.name("big", &[("b", 0, 1), ("b", 2, 1), ("b", 4, 1), ("b", 6, 1)]);
        assert_eq!(gone.len(), 3);
        assert_eq!(
            keys(named.of("big")),
            [("b", 0, 1), ("b", 2, 1), ("b", 4, 1)]
        );
    }
}
