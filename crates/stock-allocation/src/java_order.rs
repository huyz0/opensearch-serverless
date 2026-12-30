//! The iteration order of a Java `HashMap` or `ConcurrentHashMap` over
//! keys whose hash is not a string's, where an outcome depends on it.
//!
//! Ported from `java.util.HashMap` and
//! `java.util.concurrent.ConcurrentHashMap` (OpenJDK 21): a key's bucket
//! is its spread hash masked to the table, keys in one bucket keep their
//! insertion order, and the table doubles past three quarters full
//! (`HashMap` once it holds more than its threshold after an insert,
//! `ConcurrentHashMap` once it holds its threshold). Tree buckets, past
//! eight keys in one bucket, are not modelled, nor is the way a
//! `ConcurrentHashMap` resize splits a bucket (it can reverse part of a
//! bucket's order, past twelve keys).

use std::collections::HashMap;
use std::hash::Hash;

use crate::java_hash::string_hash;

/// `ShardId.hashCode`: `31 * index.hashCode() + id`, with
/// `Index.hashCode` = `31 * name.hashCode() + uuid.hashCode()`.
pub fn shard_hash(name: &str, uuid: &str, id: i32) -> i32 {
    let index = string_hash(name)
        .wrapping_mul(31)
        .wrapping_add(string_hash(uuid));
    index.wrapping_mul(31).wrapping_add(id)
}

/// Which table grows when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    /// `HashMap`: grows once its size passes three quarters.
    Hash,
    /// `ConcurrentHashMap`: grows once its size reaches three quarters.
    Concurrent,
}

/// The keys of a Java hash table, for their order alone: each key's hash
/// and the insertion that placed it, looked up by key.
#[derive(Debug, Clone)]
pub struct HashOrder<K> {
    keys: HashMap<K, (i32, u64)>,
    inserted: u64,
    capacity: usize,
    table: Table,
}

impl<K: Hash + Eq> HashOrder<K> {
    /// An empty table of sixteen buckets.
    pub fn new(table: Table) -> Self {
        Self {
            keys: HashMap::new(),
            inserted: 0,
            capacity: 16,
            table,
        }
    }

    /// `put` of a key absent or present; a present key keeps its place.
    pub fn insert(&mut self, hash: i32, key: K) {
        if self.keys.contains_key(&key) {
            return;
        }
        self.inserted = self.inserted.saturating_add(1);
        // ALLOC: one key; bounded by the table the caller orders.
        self.keys.insert(key, (hash, self.inserted));
        let threshold = self.capacity.saturating_mul(3) / 4;
        let grow = match self.table {
            Table::Hash => self.keys.len() > threshold,
            Table::Concurrent => self.keys.len() >= threshold,
        };
        if grow {
            self.capacity = self.capacity.saturating_mul(2);
        }
    }

    /// `remove`: the table does not shrink.
    pub fn remove(&mut self, key: &K) {
        self.keys.remove(key);
    }

    /// Whether `key` is present.
    #[cfg(test)]
    pub fn contains(&self, key: &K) -> bool {
        self.keys.contains_key(key)
    }

    /// The keys in the order Java iterates them.
    pub fn ordered(&self) -> Vec<&K> {
        let mask = u32::try_from(self.capacity.saturating_sub(1)).unwrap_or(u32::MAX);
        // ALLOC: one entry per key of the table.
        let mut keyed: Vec<(u32, u64, &K)> = self
            .keys
            .iter()
            .map(|(k, (h, at))| (spread(*h) & mask, *at, k))
            .collect();
        keyed.sort_unstable_by_key(|&(bucket, at, _)| (bucket, at));
        keyed.into_iter().map(|(_, _, k)| k).collect()
    }
}

/// `HashMap.hash` and `ConcurrentHashMap.spread` (the sign bit it also
/// clears is above any table mask).
fn spread(h: i32) -> u32 {
    #[allow(
        clippy::cast_sign_loss,
        reason = "Java's unsigned shift of the same bits"
    )]
    let h = h as u32;
    h ^ (h >> 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shard_hash_is_javas() {
        // new ShardId(new Index("i", "u"), 3).hashCode() in Java.
        let index = 31 * i32::from(b'i') + i32::from(b'u');
        assert_eq!(shard_hash("i", "u", 3), index * 31 + 3);
    }

    #[test]
    fn buckets_then_insertion_and_growth_by_table() {
        let mut map = HashOrder::new(Table::Hash);
        for (h, k) in [(17, "b"), (1, "a"), (33, "c")] {
            map.insert(h, k);
        }
        // 1, 17 and 33 share bucket 1 of 16: insertion order.
        assert_eq!(map.ordered(), [&"b", &"a", &"c"]);
        map.insert(1, "a");
        assert_eq!(map.ordered().len(), 3);
        // Twelve keys: a HashMap keeps 16 buckets, a ConcurrentHashMap 32.
        let mut hash = HashOrder::new(Table::Hash);
        let mut conc = HashOrder::new(Table::Concurrent);
        for i in 0..12 {
            hash.insert(i * 16, i);
            conc.insert(i * 16, i);
        }
        let in_order: Vec<i32> = hash.ordered().into_iter().copied().collect();
        assert_eq!(in_order, (0..12).collect::<Vec<_>>());
        assert_eq!(*conc.ordered()[1], 2);
        hash.insert(1, 99);
        hash.remove(&99);
        assert!(!hash.contains(&99) && hash.contains(&0));
    }
}
