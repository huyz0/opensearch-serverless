//! Which nodes try a monitor, and which registry shards a node reads.
//!
//! By default (`tenant`) every node reads every active registry shard and a
//! monitor is tried by the `claimers` live nodes with the highest rendezvous
//! weight for its name. In `shard` placement a registry shard is placed on the
//! `claimers` highest-weighted live nodes, only they read it, and they try the
//! monitors of its tenants, best first: a node's standing reads fall from every
//! active shard to about `claimers * 256 / N` of them.

use oss_cluster::placement::{ShardKey, owner};

use crate::job_loop::shard_nodes;

/// The namespace shards are placed under, apart from the other kinds'.
const NAMESPACE: &str = "alerting";

/// Where monitors are tried.
#[derive(Clone, Copy, Debug)]
pub(super) struct Placement {
    by_shard: bool,
    claimers: usize,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            by_shard: false,
            claimers: 2,
        }
    }
}

impl Placement {
    /// `by_shard` when set (`None` keeps the default), with `claimers` nodes
    /// trying each monitor or shard, at least one.
    pub(super) fn new(by_shard: Option<bool>, claimers: usize) -> Self {
        Self {
            by_shard: by_shard.unwrap_or(false),
            claimers: claimers.max(1),
        }
    }

    /// Whether `node` reads registry shard `shard`: always in `tenant`
    /// placement, and in `shard` placement when it is one of the shard's
    /// claimers (or no live list is known).
    pub(super) fn reads(&self, node: &str, live: &[&str], shard: usize) -> bool {
        !self.by_shard
            || live.is_empty()
            || shard_nodes(NAMESPACE, shard, live, self.claimers).contains(&node)
    }

    /// The nodes that try monitor `name`, held by registry shard `shard`,
    /// best first: the shard's claimers in `shard` placement (the same for
    /// every monitor of the shard), the monitor's own otherwise.
    pub(super) fn ranking<'a>(&self, name: &str, shard: usize, live: &[&'a str]) -> Vec<&'a str> {
        if self.by_shard {
            shard_nodes(NAMESPACE, shard, live, self.claimers)
        } else {
            ranked(ShardKey::new(name, 0), live, self.claimers)
        }
    }

    /// Whether the ranking is the same for every monitor of a shard, so a
    /// refresh can compute it once a shard.
    pub(super) fn per_shard(&self) -> bool {
        self.by_shard
    }

    /// Whether `node` is the first (`Some(false)`) or a later (`Some(true)`)
    /// of `ranking`, or not in it.
    pub(super) fn role_in(node: &str, ranking: &[&str]) -> Option<bool> {
        ranking.iter().position(|n| *n == node).map(|at| at > 0)
    }

    /// [`Placement::role_in`] over the ranking of monitor `name` in `shard`.
    #[cfg(test)]
    pub(super) fn role(&self, node: &str, name: &str, shard: usize, live: &[&str]) -> Option<bool> {
        Self::role_in(node, &self.ranking(name, shard, live))
    }
}

/// The `claimers` live nodes with the highest rendezvous weight for `key`,
/// best first.
fn ranked<'a>(key: ShardKey, live: &[&'a str], claimers: usize) -> Vec<&'a str> {
    // ALLOC: at most `claimers` ids and one candidate list, once a monitor a refresh.
    let mut rest: Vec<&'a str> = live.to_vec();
    let mut out = Vec::new();
    for _ in 0..claimers {
        let Some(best) = owner(key, rest.iter().copied()) else {
            break;
        };
        rest.retain(|n| *n != best);
        out.push(best);
    }
    out
}

#[cfg(test)]
mod tests;
