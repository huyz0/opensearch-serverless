# Stock shard allocation: auto-expanded replicas

Stock OpenSearch 3.10.0's `AllocationService.adaptAutoExpandReplicas` in `oss-stock-allocation`. Before each reroute, an index with `index.auto_expand_replicas` gets the replica count its range and the data nodes it may expand to call for, so a Rust cluster manager keeps a `0-all` index (the security index, the hybrid indices of stock mode) on every node as nodes join and leave. Until now such a reroute was refused. Java's join task also adapts counts in the join's own publication, without a reroute: `AllocationService::adapt_auto_expand_replicas` offers that step alone. The Rust leader's join task calls it through its host's allocator (`oss-stock-leader`, AC-22 of its spec); until the node wires that allocator, the change lands with the next reroute, one publication later.

## Scope

- **Desired count** (`AutoExpandReplicas.getDesiredNumberOfReplicas`): the data nodes, search nodes left out, the deciders do not refuse by `shouldAutoExpandToNode`, less one, capped by the range's max; below the range's min, no change. A range whose min is above its max is refused with Java's message. A state with no auto-expand range at all skips the step without building anything. Only open indices and closed ones verified before closing; `index.blocks.search_only` indices are skipped.
- **Routing** (`RoutingTable.Builder.updateNumberOfReplicas`): the current count is shard 0's writer replicas. More: each shard gets new unassigned replicas, peer recovery, `REPLICA_ADDED` with no message and the host's wall clock. Fewer: shard by shard in ascending order, an unassigned replica if there is one, else the first replica, is dropped, never a search replica; at a shard with no replica Java stops.
- **Metadata**: `index.number_of_replicas` set, the settings version and the index version raised, then the index put again as `Metadata.Builder.put` does (version raised once more, indices reordered as Java's map holds them).
- **The round** runs on the adapted state, and a reroute that only adapted a count still returns a state. This runs for every reroute, the service built with or without its allocators (`routing_only`), as Java's public `reroute` always does; Java's started, failed and dead-node paths never adapt, nor do these here.

Not ported, still refused: a search replica count `index.auto_expand_search_replicas` would change (`AutoExpandSearchReplicas`), which comes with the search replica work.

## Acceptance criteria

- AC-1: every round Java 3.10.0 recorded in `crates/stock-allocation/tests/fixtures/balancer.txt` replays here, now with scenarios that grow a `0-all` index, adapt two indices in one round, drop an unassigned replica, drop an assigned one, go to zero replicas, clamp to a range's max, leave out a node the index filter excludes, drop the delayed replica of a node that left, leave out search nodes, keep a search replica while dropping a writer one, and adapt a closed index only when verified before closing.
- AC-2: a reroute sets the count each range calls for (`0-1`, `1-1`, `false`, an unreachable `3-4`, `0-all`, `0-0`), leaves closed and search-only indices alone, stops shrinking at a shard with no replica, refuses a search replica change, a range that does not parse and one whose min is above its max.
- AC-3: the step alone returns no state when nothing changes, and the adapted state with its new unassigned replicas otherwise.
- AC-4: crate coverage stays at or above 95% of lines; module size, layering and port-map checks pass.
