//! The balancer's model of each node: how many copies it holds, of each
//! index, and which (`ModelNode`, `ModelIndex`).
//!
//! Ported from `BalancedShardsAllocator.java` at 3.10.0. Java's model
//! holds `ShardRouting` objects, some of which never reach the routing
//! table: a copy the deciders throttle still counts on the node it was
//! meant for. Here each model copy carries the copy and, when it is one
//! the round's nodes hold, its slot.

use std::collections::HashMap;

use crate::copy::Copy;
use crate::nodes::Slot;

/// A copy as the model counts it.
#[derive(Debug, Clone)]
pub(crate) struct ModelCopy {
    /// The copy, as it was when the model took it.
    pub copy: Copy,
    /// Its slot among the round's copies; `None` for a copy only the
    /// model holds.
    pub slot: Option<Slot>,
}

/// One index's copies on one node (`ModelIndex`).
#[derive(Debug, Clone, Default)]
pub(crate) struct ModelIndex {
    copies: Vec<ModelCopy>,
}

impl ModelIndex {
    /// The copies, in the order they came.
    pub(crate) fn copies(&self) -> &[ModelCopy] {
        &self.copies
    }

    fn primaries(&self) -> i32 {
        count(self.copies.iter().filter(|c| c.copy.primary()))
    }

    /// `highestPrimary`: the highest shard number of a primary here, or -1.
    fn highest_primary(&self) -> i32 {
        self.copies
            .iter()
            .filter(|c| c.copy.primary())
            .map(|c| c.copy.shard.id)
            .max()
            .unwrap_or(-1)
    }
}

/// One node of the model (`ModelNode`).
#[derive(Debug, Clone)]
pub(crate) struct ModelNode {
    /// The node id.
    pub id: String,
    indices: HashMap<String, ModelIndex>,
    shards: i32,
    primaries: i32,
}

impl ModelNode {
    pub(crate) fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            indices: HashMap::new(),
            shards: 0,
            primaries: 0,
        }
    }

    /// `getIndex`.
    pub(crate) fn index(&self, index: &str) -> Option<&ModelIndex> {
        self.indices.get(index)
    }

    /// `numShards()`.
    pub(crate) fn shards(&self) -> i32 {
        self.shards
    }

    /// `numShards(index)`.
    pub(crate) fn shards_of(&self, index: &str) -> i32 {
        self.indices
            .get(index)
            .map_or(0, |i| count(i.copies.iter()))
    }

    /// `numPrimaryShards()`.
    pub(crate) fn primaries(&self) -> i32 {
        self.primaries
    }

    /// `numPrimaryShards(index)`.
    pub(crate) fn primaries_of(&self, index: &str) -> i32 {
        self.indices.get(index).map_or(0, ModelIndex::primaries)
    }

    /// `highestPrimary(index)`.
    pub(crate) fn highest_primary(&self, index: &str) -> i32 {
        self.indices
            .get(index)
            .map_or(-1, ModelIndex::highest_primary)
    }

    /// `addShard`.
    pub(crate) fn add(&mut self, copy: Copy, slot: Option<Slot>) {
        let primary = copy.primary();
        // ALLOC: one entry per index with copies on the node.
        let index = self
            .indices
            .entry(copy.shard.index.name.clone())
            .or_default();
        // ALLOC: one entry per copy the model counts on the node.
        index.copies.push(ModelCopy { copy, slot });
        if primary {
            self.primaries = self.primaries.saturating_add(1);
        }
        self.shards = self.shards.saturating_add(1);
    }

    /// `removeShard`: the counts drop even when the model lacks the copy,
    /// as Java's do.
    pub(crate) fn remove(&mut self, copy: &Copy) {
        let name = &copy.shard.index.name;
        if let Some(index) = self.indices.get_mut(name) {
            if let Some(at) = index.copies.iter().position(|c| c.copy == *copy) {
                index.copies.remove(at);
            }
            if index.copies.is_empty() {
                self.indices.remove(name);
            }
        }
        if copy.primary() {
            self.primaries = self.primaries.saturating_sub(1);
        }
        self.shards = self.shards.saturating_sub(1);
    }
}

fn count<T>(items: impl Iterator<Item = T>) -> i32 {
    i32::try_from(items.count()).unwrap_or(i32::MAX)
}
