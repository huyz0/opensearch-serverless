# oss-stock-allocation

Stock OpenSearch's shard allocation, so a Rust cluster manager in a stock cluster moves shards as the Java one would ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md)). Sans-IO, ported from 3.10.0's `org.opensearch.cluster.routing` and `routing.allocation`. Specs: [routing core](../../docs/specs/stock-allocation/SPEC.md), [deciders](../../docs/specs/stock-allocation-deciders/SPEC.md), [balancer and reroute](../../docs/specs/stock-allocation-balancer/SPEC.md).

## Owns
The routing core of `AllocationService`: `RoutingNodes` (each node's copies, each shard's assigned copies, the unassigned ones, the recovery tallies), the moves of a copy (`copy`), starting shards, failing shards with stale ids, dropping a departed node's copies with promotion of the active replica on the oldest version, the in-sync allocation ids and primary terms those moves imply (`metadata_update`), the unassigned infos and the delayed allocation of copies whose node left (`unassigned`, `delay`), and the time settings they read. The deciders' framework (`decision`, `allocation`, `deciders`) every question a decider answers, and every stock decider but the disk thresholds, explanations in Java's words (`summary`). The balanced allocator (`balancer`) and reroute (`reroute`), with the shuffles Java draws at the start of a round (`random`). Not yet: the disk-threshold deciders, the gateway allocators.

## Depends on
`oss-stock-cluster-state` for `ClusterState`, `Metadata`, `RoutingTable` and `ShardRouting`; `oss-transport` for `DiscoveryNode` and the wire version. Nothing depends on it yet; the stock leader crate will.

## Entry points
`AllocationService::apply_started_shards`, `apply_failed_shards`, `disassociate_dead_nodes` and `reroute` take a state and a `Host` (the `DelayClock` the last round returned, the round's `Clock`, its `AllocationIds` and its `Randomness`) and return an `Outcome`: the next state (`None` when nothing changed) and the delay clock for the next round. `next_delayed_allocation` says when to reroute for the first delayed copy. `Deciders::stock()` answers `can_allocate_on`, `can_remain` and `can_allocate` over a `RoutingAllocation`. `disassociate_dead_nodes` leaves out Java's reroute: call `reroute` on its result. `AllocationService::routing_only` skips the allocator, as Java does with allocators that place nothing. Tests: `tests/it/recorded.rs`, `tests/it/deciders.rs` and `tests/it/balancer.rs` (every case Java recorded), `tests/it/edges.rs`, and unit tests beside each module.

## Limits
- No gateway allocators: a round with a copy they would take is refused, unless the service is built `without_gateway` (the balancer then places every copy, as Java's with a gateway that places nothing). No cluster info, so expected sizes are unavailable. Indices on remote-capable pools and reroutes that need an auto-expand replica or search replica change are refused.
- Refused: a round while the cluster migrates to a remote store, and a state carrying a restore in progress (`RestoreInProgressUpdater` is not ported). Shard splits are not modelled.
- Deciders rebuild node filters and re-read settings on every question, which the balancer multiplies by copies and nodes; unmeasured on large clusters. An awareness count skips a copy whose node lacks the attribute, where Java throws.
- The filter decider's rule for replicas during a remote-store migration is left out (such rounds are refused); an unassigned info's failure prints without Java's nested detail.
