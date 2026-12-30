//! The weight of a node for an index: how far it sits above the average
//! in copies overall and copies of the index, plus a large penalty for
//! each constraint it breaks.
//!
//! Ported from `BalancedShardsAllocator.WeightFunction`,
//! `AllocationConstraints`, `RebalanceConstraints`, `Constraint` and
//! `ConstraintTypes` at 3.10.0. Java sums the penalties in its map's
//! order, through a double; the order is kept, so a huge primary
//! threshold rounds as it does there.

use super::model::ModelNode;
use super::settings::BalancerSettings;
use crate::java_hash::JavaHashSet;

/// `CONSTRAINT_WEIGHT`.
const CONSTRAINT_WEIGHT: i64 = 1_000_000;

const INDEX_PRIMARY: &str = "index.primary.shard.balance.constraint";
const CLUSTER_PRIMARY: &str = "cluster.primary.shard.balance.constraint";
const CLUSTER_PRIMARY_REBALANCE: &str = "cluster.primary.shard.rebalance.constraint";
const INDEX_SHARDS_PER_NODE: &str = "index.shard.count.constraint";

/// The averages the weights compare against (`ShardsBalancer`).
pub(crate) trait Averages {
    /// `avgShardsPerNode()`.
    fn shards(&self) -> f32;
    /// `avgShardsPerNode(index)`.
    fn shards_of(&self, index: &str) -> f32;
    /// `avgPrimaryShardsPerNode()`.
    fn primaries(&self) -> f32;
    /// `avgPrimaryShardsPerNode(index)`.
    fn primaries_of(&self, index: &str) -> f32;
}

#[derive(Debug, Clone, Copy)]
enum Breach {
    /// `isIndexShardsPerNodeBreached`.
    IndexShards,
    /// `isPerIndexPrimaryShardsPerNodeBreached`.
    IndexPrimaries,
    /// `isPrimaryShardsPerNodeBreached(buffer)`.
    Primaries(f32),
}

#[derive(Debug, Clone)]
struct Constraint {
    key: &'static str,
    breach: Breach,
    enabled: bool,
}

/// `WeightFunction` with its two constraint sets.
#[derive(Debug, Clone)]
pub(crate) struct Weights {
    theta0: f32,
    theta1: f32,
    primary_threshold: i64,
    allocation: Vec<Constraint>,
    rebalance: Vec<Constraint>,
}

impl Weights {
    pub(crate) fn new(s: &BalancerSettings) -> Self {
        let sum = s.index_balance + s.shard_balance;
        let allocation = in_java_order(vec![
            Constraint {
                key: INDEX_SHARDS_PER_NODE,
                breach: Breach::IndexShards,
                enabled: true,
            },
            Constraint {
                key: INDEX_PRIMARY,
                breach: Breach::IndexPrimaries,
                enabled: s.prefer_primary_balance,
            },
            Constraint {
                key: CLUSTER_PRIMARY,
                breach: Breach::Primaries(0.0),
                enabled: s.prefer_primary_balance,
            },
        ]);
        let rebalance = in_java_order(vec![
            Constraint {
                key: INDEX_PRIMARY,
                breach: Breach::IndexPrimaries,
                enabled: s.prefer_primary_balance,
            },
            Constraint {
                key: CLUSTER_PRIMARY_REBALANCE,
                breach: Breach::Primaries(s.primary_buffer),
                enabled: s.prefer_primary_rebalance,
            },
        ]);
        Self {
            theta0: s.shard_balance / sum,
            theta1: s.index_balance / sum,
            primary_threshold: s.primary_constraint_threshold,
            allocation,
            rebalance,
        }
    }

    /// `weight`.
    pub(crate) fn weight(&self, avg: &dyn Averages, node: &ModelNode, index: &str) -> f32 {
        let shards = node.shards() as f32 - avg.shards();
        let of_index = node.shards_of(index) as f32 - avg.shards_of(index);
        self.theta0 * shards + self.theta1 * of_index
    }

    /// `weightWithAllocationConstraints`.
    pub(crate) fn allocation(&self, avg: &dyn Averages, node: &ModelNode, index: &str) -> f32 {
        self.weight(avg, node, index) + self.penalty(&self.allocation, avg, node, index) as f32
    }

    /// `weightWithRebalanceConstraints`.
    pub(crate) fn rebalance(&self, avg: &dyn Averages, node: &ModelNode, index: &str) -> f32 {
        self.weight(avg, node, index) + self.penalty(&self.rebalance, avg, node, index) as f32
    }

    /// `ConstraintParams.weight`: a long summed through doubles.
    fn penalty(
        &self,
        set: &[Constraint],
        avg: &dyn Averages,
        node: &ModelNode,
        index: &str,
    ) -> i64 {
        let mut total: i64 = 0;
        for c in set.iter().filter(|c| c.enabled) {
            if breached(c.breach, avg, node, index) {
                let weight = match c.key {
                    CLUSTER_PRIMARY | CLUSTER_PRIMARY_REBALANCE => self.primary_threshold,
                    _ => CONSTRAINT_WEIGHT,
                };
                // ARITH: Java's `long += double` narrows a double sum;
                // `as` saturates as Java's narrowing does.
                #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
                {
                    total = (total as f64 + weight as f64) as i64;
                }
            }
        }
        total
    }
}

/// The constraints in the order Java's `HashMap` of them iterates.
fn in_java_order(constraints: Vec<Constraint>) -> Vec<Constraint> {
    let mut keys = JavaHashSet::new();
    for c in &constraints {
        keys.insert(c.key);
    }
    keys.ordered()
        .into_iter()
        .filter_map(|k| constraints.iter().find(|c| c.key == k).cloned())
        .collect()
}

/// `(int) Math.ceil(value)` of a float widened to a double.
fn ceil_int(value: f32) -> i32 {
    // ARITH: Java's double-to-int narrowing saturates and maps NaN to 0,
    // as `as` does.
    #[allow(clippy::cast_possible_truncation)]
    let ceiled = f64::from(value).ceil() as i32;
    ceiled
}

fn breached(breach: Breach, avg: &dyn Averages, node: &ModelNode, index: &str) -> bool {
    match breach {
        Breach::IndexShards => node.shards_of(index) >= ceil_int(avg.shards_of(index)),
        Breach::IndexPrimaries => node.primaries_of(index) >= ceil_int(avg.primaries_of(index)),
        Breach::Primaries(buffer) => node.primaries() >= ceil_int(avg.primaries() * (1.0 + buffer)),
    }
}
