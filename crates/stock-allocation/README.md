# oss-stock-allocation

Stock OpenSearch's shard allocation, so a Rust cluster manager in a stock cluster moves shards as the Java one would ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)). Sans-IO, ported from 3.10.0's `org.opensearch.cluster.routing` and `routing.allocation`. Specs: [routing core](../../docs/specs/stock-allocation/SPEC.md), [deciders](../../docs/specs/stock-allocation-deciders/SPEC.md).

## Owns
The routing core of `AllocationService`: `RoutingNodes` (each node's copies, each shard's assigned copies, the unassigned ones, the recovery tallies), the moves of a copy (`copy`), starting shards, failing shards with stale ids, dropping a departed node's copies with promotion of the active replica on the oldest version, the in-sync allocation ids and primary terms those moves imply (`metadata_update`), the unassigned infos and the delayed allocation of copies whose node left (`unassigned`, `delay`), and the time settings they read. The deciders' framework (`decision`, `allocation`, `deciders`) every question a decider answers, and the max-retry, resize, replica-after-primary, rebalance-when-active, concurrent-recoveries, enable, node-version, snapshot and restore in progress, filter, search-replica, same-shard and awareness deciders, explanations in Java's words (`summary`). Not yet: the throttling, shards-limit, rebalance, target-pool, node-load, deployment, migration and disk deciders, the gateway allocators, the balanced allocator, reroute.

## Depends on
`oss-stock-cluster-state` for `ClusterState`, `Metadata`, `RoutingTable` and `ShardRouting`; `oss-transport` for `DiscoveryNode` and the wire version. Nothing depends on it yet; the stock leader crate will.

## Entry points
`AllocationService::apply_started_shards`, `apply_failed_shards`, `disassociate_dead_nodes` take a state, a `DelayClock` and a `Clock` and return an `Outcome`: the next state (`None` when nothing changed) and the delay clock for the next round. `next_delayed_allocation` says when to reroute for the first delayed copy. `Deciders::stock()` answers `can_allocate_on`, `can_remain` and `can_allocate` over a `RoutingAllocation`. `RoutingNodes` is public for the allocators to come. Tests: `tests/it/recorded.rs` and `tests/it/deciders.rs` (every case Java recorded), `tests/it/edges.rs`, and unit tests beside each module.

## Limits
- No reroute yet: a failed-shard round ends with the delay markers, as Java's does with allocators that place nothing; dead nodes are disassociated without the reroute that follows in Java.
- Refused: a round while the cluster migrates to a remote store, and a state carrying a restore in progress (`RestoreInProgressUpdater` is not ported). Shard splits are not modelled.
- Java shuffles unassigned copies each round; here they keep their order.
- Deciders rebuild node filters and re-read settings on every question; the allocators will want them memoised per round. An awareness count skips a copy whose node lacks the attribute, where Java throws.
- The filter decider's rule for replicas during a remote-store migration is left out (such rounds are refused); an unassigned info's failure prints without Java's nested detail.
