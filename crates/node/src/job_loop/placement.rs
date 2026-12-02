//! Which live nodes read a registry shard, so a kind in `shard` placement
//! reads about `claimers * shards / nodes` shards a refresh and not all of
//! them (docs/specs/job-framework, slice 6;
//! [ADR 0103](../../../../docs/adr/0103-one-job-framework-on-the-schedule-registry-and-node-tasks.md)).
//!
//! Every node computes the answer from the live list alone, as shard
//! placement does, so they agree without asking each other. A node that is
//! wrong for a refresh reads a shard it does not own or skips one; the claim
//! register still lets one node run a slot, and the next refresh agrees.

use oss_cluster::placement::{ShardKey, owner};

/// The `claimers` live nodes with the highest rendezvous weight for registry
/// shard `shard` of `namespace`, best first; fewer when fewer are live.
#[must_use]
pub fn shard_nodes<'a>(
    namespace: &str,
    shard: usize,
    live: &[&'a str],
    claimers: usize,
) -> Vec<&'a str> {
    let key = ShardKey::new(namespace, i32::try_from(shard).unwrap_or(i32::MAX));
    // ALLOC: at most `claimers` ids and one candidate list, once a shard a refresh.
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

/// The registry shards `node` reads: those whose `claimers` nodes include it.
#[must_use]
pub fn shards_of(namespace: &str, node: &str, live: &[&str], claimers: usize) -> Vec<usize> {
    // ALLOC: at most the 256 registry shards, once a refresh.
    (0..oss_format::REGISTRY_SHARDS)
        .filter(|shard| shard_nodes(namespace, *shard, live, claimers).contains(&node))
        .collect()
}
