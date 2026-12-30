//! One batch's fetch from the data nodes: which nodes are asked, which
//! answered, which failed, and the answers kept for the batch's shards.
//!
//! Ported from `server/src/main/java/org/opensearch/gateway/AsyncShardFetch.java`,
//! `AsyncShardFetchCache.java` and `AsyncShardBatchFetch.java` at 3.10.0
//! (`fetchData`, `processAsyncFetch`, `fillShardCacheWithDataNodes`,
//! `findNodesToFetch`, `getCacheData`, the node entries and the per-shard
//! answers of `ShardBatchCache`). The host carries the requests and
//! answers; a node's answer from an older fetching round is dropped.

use std::collections::{HashMap, HashSet};

use oss_transport::node::DiscoveryNode;

use crate::copy::ShardId;
use crate::java_hash::{JavaHashSet, string_hash};
use crate::java_order::{HashOrder, Table};

/// A node's place in the fetch (`BaseNodeEntry`).
#[derive(Debug, Clone, Default)]
pub(super) struct NodeEntry {
    fetching: bool,
    /// The answer arrived; its shards are in `answers`.
    answered: bool,
    failed: bool,
    /// Its answer would have passed the cache's budget: not asked again
    /// until the cache is cleaned.
    refused: bool,
    round: u64,
    /// Each batched shard's answer from this node; a shard the node
    /// answered null for is absent.
    pub(super) answers: HashMap<ShardId, Answer>,
}

/// What a node said of one shard: the started-shard state for a
/// primary's batch, the store's files for a replica's.
#[derive(Debug, Clone)]
pub enum Answer {
    /// `GatewayStartedShard`.
    Started(Box<oss_stock_wire::gateway::GatewayStartedShard>),
    /// `StoreFilesEntry`: the store's files, or why they could not be read.
    Store(Box<oss_stock_wire::gateway::StoreFilesEntry>),
}

impl Answer {
    /// About how many bytes the answer holds, for the cache's budget:
    /// its strings, its exception as read off the wire, and a fixed
    /// share per value.
    pub(super) fn bytes(&self) -> usize {
        match self {
            Self::Started(s) => FIXED
                .saturating_add(s.allocation_id.as_ref().map_or(0, String::len))
                .saturating_add(s.store_exception.as_ref().map_or(0, exception_bytes))
                .saturating_add(s.checkpoint.as_ref().map_or(0, |c| {
                    c.metadata
                        .iter()
                        .fold(FIXED.saturating_add(c.codec.len()), |sum, (name, f)| {
                            sum.saturating_add(name.len()).saturating_add(file_bytes(f))
                        })
                })),
            Self::Store(entry) => entry
                .store
                .snapshot
                .files
                .iter()
                .fold(FIXED, |sum, f| sum.saturating_add(file_bytes(f))),
        }
    }
}

/// The share of each value in [`Answer::bytes`].
const FIXED: usize = 128;

fn file_bytes(f: &oss_stock_wire::gateway::StoreFileMetadata) -> usize {
    FIXED
        .saturating_add(f.name.len())
        .saturating_add(f.checksum.len())
        .saturating_add(f.hash.len())
}

/// An exception's size: the bytes it was read from, or for one built
/// here its messages.
fn exception_bytes(e: &oss_stock_wire::exception::WireException) -> usize {
    let mut sum = FIXED.saturating_add(e.raw.len());
    let mut at = Some(&e.exception);
    while let Some(x) = at {
        sum = sum.saturating_add(x.message.as_ref().map_or(0, String::len));
        at = x.cause.as_deref();
    }
    sum
}

/// The fetch of one batch.
#[derive(Debug, Clone, Default)]
pub(super) struct Fetcher {
    /// By node id, in the order Java's `HashMap` holds them.
    nodes: HashMap<String, NodeEntry>,
    order: JavaHashSet,
    /// The last fetching round handed out (`round`).
    round: u64,
    /// The nodes each shard was kept off since the last complete data
    /// (`shardToIgnoreNodes`).
    ignored: HashMap<ShardId, HashSet<String>>,
    /// The bytes of answers kept, kept up to date.
    bytes: usize,
}

/// A complete fetch: the answers by node, in the order Java's
/// `HashMap<DiscoveryNode, _>` iterates them, and the nodes each shard
/// was kept off while it ran, to keep it off them in this round too.
pub(super) struct Data {
    pub(super) nodes: Vec<(String, NodeEntry)>,
    pub(super) ignored: HashMap<ShardId, HashSet<String>>,
}

/// What `fetch_data` found.
pub(super) enum Fetched {
    /// Some node has not answered: the batch waits.
    Waiting,
    /// Every node answered or failed.
    Data(Data),
}

impl Fetcher {
    /// `fetchData`: add the shards' ignored nodes, add new data nodes
    /// and drop nodes gone from the cluster (`all`), ask every data node
    /// not yet asked (`asked` gets one fetching round and the node ids),
    /// and say whether the data is complete. A complete answer with
    /// failed nodes, or with shards kept off nodes, asks for a reroute
    /// (`reroute`).
    pub(super) fn fetch_data(
        &mut self,
        all: &HashSet<&str>,
        data_nodes: &[&DiscoveryNode],
        ignored: Vec<(ShardId, Vec<String>)>,
        asked: &mut Option<(u64, Vec<String>)>,
        reroute: &mut bool,
    ) -> Fetched {
        for (shard, nodes) in ignored {
            // ALLOC: one set per batched shard, one entry per node.
            self.ignored.entry(shard).or_default().extend(nodes);
        }
        for node in data_nodes {
            if !self.nodes.contains_key(&node.id) {
                // ALLOC: one entry per data node of the cluster.
                self.nodes.insert(node.id.clone(), NodeEntry::default());
                self.order.insert(&node.id);
            }
        }
        let gone: Vec<String> = self
            .nodes
            .keys()
            .filter(|id| !all.contains(id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            self.remove_node(&id);
        }
        let to_fetch: Vec<String> = self
            .ordered_ids()
            .into_iter()
            .filter(|id| {
                self.nodes
                    .get(id)
                    .is_some_and(|e| !e.answered && !e.failed && !e.fetching && !e.refused)
            })
            .collect();
        if !to_fetch.is_empty() {
            self.round = self.round.saturating_add(1);
            for id in &to_fetch {
                if let Some(entry) = self.nodes.get_mut(id) {
                    entry.fetching = true;
                    entry.round = self.round;
                }
            }
            *asked = Some((self.round, to_fetch));
        }
        if self.nodes.values().any(|e| e.fetching) {
            return Fetched::Waiting;
        }
        let mut failed = false;
        // ALLOC: one entry per data node.
        let mut data = HashOrder::new(Table::Hash);
        let mut kept = HashMap::new();
        let by_id: HashMap<&str, &DiscoveryNode> =
            data_nodes.iter().map(|n| (n.id.as_str(), *n)).collect();
        for id in self.ordered_ids() {
            let Some(entry) = self.nodes.get(&id) else {
                continue;
            };
            if entry.failed {
                self.remove_node(&id);
                failed = true;
            } else if entry.refused {
                // Left out without a reroute: asking again cannot fit.
            } else if let Some(node) = by_id.get(id.as_str()) {
                data.insert(string_hash(&node.ephemeral_id), id.clone());
                kept.insert(id.clone(), entry.clone());
            }
        }
        let ignored = std::mem::take(&mut self.ignored);
        if failed || ignored.values().any(|n| !n.is_empty()) {
            *reroute = true;
        }
        let nodes = data
            .ordered()
            .into_iter()
            .filter_map(|id| kept.remove(id).map(|e| (id.clone(), e)))
            .collect();
        Fetched::Data(Data { nodes, ignored })
    }

    /// `processResponses` for one node: its answers to this batch's
    /// shards, kept only from the round the node was asked in.
    pub(super) fn answered(
        &mut self,
        node: &str,
        round: u64,
        answers: impl IntoIterator<Item = (ShardId, Answer)>,
        batched: impl Fn(&ShardId) -> bool,
    ) {
        let Some(entry) = self.nodes.get_mut(node) else {
            return;
        };
        if entry.round != round || entry.failed || !entry.fetching {
            return;
        }
        for (shard, answer) in answers {
            if batched(&shard) {
                self.bytes = self.bytes.saturating_add(answer.bytes());
                // ALLOC: one answer per batched shard, within the cache's budget.
                if let Some(old) = entry.answers.insert(shard, answer) {
                    self.bytes = self.bytes.saturating_sub(old.bytes());
                }
            }
        }
        entry.fetching = false;
        entry.answered = true;
    }

    /// `handleNodeFailure`: a retryable failure asks the node again,
    /// another one marks it failed until the next complete data.
    pub(super) fn failed(&mut self, node: &str, round: u64, retryable: bool) {
        let Some(entry) = self.nodes.get_mut(node) else {
            return;
        };
        if entry.round != round || entry.failed || !entry.fetching {
            return;
        }
        entry.fetching = false;
        if !retryable {
            entry.failed = true;
        }
    }

    /// An answer that would pass the cache's budget: the node is left
    /// out of this batch until the cache is cleaned, so a reroute does
    /// not ask it again for an answer that cannot fit.
    pub(super) fn refused(&mut self, node: &str, round: u64) {
        let Some(entry) = self.nodes.get_mut(node) else {
            return;
        };
        if entry.round != round || entry.failed || !entry.fetching {
            return;
        }
        entry.fetching = false;
        entry.refused = true;
    }

    /// Takes back the asking of `node` in `round`, whose request never
    /// left: the next round asks it again.
    pub(super) fn unask(&mut self, node: &str, round: u64) {
        if let Some(entry) = self.nodes.get_mut(node)
            && entry.fetching
            && entry.round == round
        {
            entry.fetching = false;
        }
    }

    /// `clearShard`: a shard leaves the batch.
    pub(super) fn clear_shard(&mut self, shard: &ShardId) {
        for entry in self.nodes.values_mut() {
            if let Some(old) = entry.answers.remove(shard) {
                self.bytes = self.bytes.saturating_sub(old.bytes());
            }
        }
        self.ignored.remove(shard);
    }

    /// `clearCacheForNode`: the node is asked again.
    pub(super) fn clear_node(&mut self, node: &str) {
        self.remove_node(node);
    }

    /// `getNumberOfInFlightFetches`.
    pub(super) fn in_flight(&self) -> usize {
        self.nodes.values().filter(|e| e.fetching).count()
    }

    /// About how many bytes of answers the batch keeps.
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    /// How many nodes are left out for answers past the budget.
    pub(super) fn refused_nodes(&self) -> usize {
        self.nodes.values().filter(|e| e.refused).count()
    }

    fn remove_node(&mut self, id: &str) {
        if let Some(entry) = self.nodes.remove(id) {
            let gone = entry
                .answers
                .values()
                .fold(0usize, |sum, a| sum.saturating_add(a.bytes()));
            self.bytes = self.bytes.saturating_sub(gone);
        }
        self.order.remove(id);
    }

    fn ordered_ids(&self) -> Vec<String> {
        self.order
            .ordered()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
