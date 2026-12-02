//! The readers a writer counts as having each shard open, bounded: past
//! [`MAX_SHARDS`] shards the one pushed to longest ago is forgotten.
//!
//! Every change is made under one lock by the caller, so a push answer and a
//! reader's held-shards request on the same shard cannot lose each other's
//! reader, and finding the shard to forget takes a lookup, not a scan.

use std::collections::{BTreeMap, BTreeSet};

/// How many shards' open readers are remembered.
pub const MAX_SHARDS: usize = 4096;

/// A shard: its index name and number.
type Shard = (String, u32);

/// Each shard's open readers, and the shards by when they were last pushed.
#[derive(Default)]
pub(crate) struct OpenReaders {
    /// Each shard's readers, with the tick it was last noted at.
    shards: BTreeMap<Shard, (u64, BTreeSet<String>)>,
    /// Each remembered shard by its tick, oldest first.
    by_use: BTreeMap<u64, Shard>,
    tick: u64,
    evicted: u64,
}

impl OpenReaders {
    /// Counts `reader` as having the shard open or not, as it answered. A
    /// shard left with no reader is forgotten.
    pub(crate) fn note(&mut self, index: &str, shard: u32, reader: &str, open: bool) {
        // ALLOC: one key a shard noted, at most MAX_SHARDS kept.
        let key = (index.to_owned(), shard);
        let tick = self.tick;
        self.tick = tick.saturating_add(1);
        if let Some((used, readers)) = self.shards.get_mut(&key) {
            self.by_use.remove(used);
            if open {
                // ALLOC: one name a reader that has the shard open.
                readers.insert(reader.to_owned());
            } else {
                readers.remove(reader);
            }
            if readers.is_empty() {
                self.shards.remove(&key);
            } else {
                *used = tick;
                self.by_use.insert(tick, key);
            }
            return;
        }
        if !open {
            return;
        }
        if self.shards.len() >= MAX_SHARDS
            && let Some((_, oldest)) = self.by_use.pop_first()
        {
            self.shards.remove(&oldest);
            self.evicted = self.evicted.saturating_add(1);
        }
        // ALLOC: one name a reader that has the shard open.
        let readers = BTreeSet::from([reader.to_owned()]);
        self.by_use.insert(tick, key.clone());
        self.shards.insert(key, (tick, readers));
    }

    /// Counts `reader` as having the shard open without counting the shard
    /// as used: a shard already kept keeps its place in the order.
    pub(crate) fn remind(&mut self, index: &str, shard: u32, reader: &str) {
        // ALLOC: one key a shard a reminder names.
        match self.shards.get_mut(&(index.to_owned(), shard)) {
            Some((_, readers)) => {
                if !readers.contains(reader) {
                    // ALLOC: one name a reader that has the shard open.
                    readers.insert(reader.to_owned());
                }
            }
            None => self.note(index, shard, reader, true),
        }
    }

    /// Counts `reader` as having no shard open.
    pub(crate) fn forget(&mut self, reader: &str) {
        let by_use = &mut self.by_use;
        self.shards.retain(|_, (used, readers)| {
            readers.remove(reader);
            let keep = !readers.is_empty();
            if !keep {
                by_use.remove(used);
            }
            keep
        });
    }

    /// The readers of a shard.
    pub(crate) fn readers(&self, index: &str, shard: u32) -> Vec<String> {
        // ALLOC: one key a lookup, and one name a reader, a hot shard's few.
        self.shards
            .get(&(index.to_owned(), shard))
            .map(|(_, open)| open.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// How many shards have a reader.
    pub(crate) fn len(&self) -> usize {
        self.shards.len()
    }

    /// How many shards were forgotten at the bound.
    pub(crate) fn evicted(&self) -> u64 {
        self.evicted
    }
}

#[cfg(test)]
mod tests;
