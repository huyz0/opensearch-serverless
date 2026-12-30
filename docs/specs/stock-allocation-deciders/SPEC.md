# Stock shard allocation: deciders

Stock OpenSearch 3.10.0's allocation deciders in `oss-stock-allocation`, so a Rust cluster manager places shards where a Java one would. The decider set is built in two parts. This spec covers the first: the framework and the deciders that stock-cluster placement relies on. The routing core it builds on is [docs/specs/stock-allocation](../stock-allocation/SPEC.md).

## Scope

- `Decision` (`NO`, `THROTTLE`, `YES`; single with label and explanation, multi), `AllocationDeciders` (short-circuit on `NO` unless debugging, debug modes on and excluding yes), `RoutingAllocation` (the round's routing nodes, metadata, nodes, merged cluster settings, clock, shards ignored per node, debug mode, the round's memo of awareness values).
- Deciders: `filter` (cluster and index require/include/exclude, `DiscoveryNodeFilters`, `Regex.simpleMatch`), `awareness` (attributes, forced values, values of nodes the cluster exclude filter leaves out), `same_shard` (node and same host), `replica_after_primary_active`, `max_retry`.
- Explanations in Java's words, built only when the round debugs.

Later: enable, node version, throttling, concurrent recoveries and rebalance, cluster rebalance, rebalance only when active, shards limit, resize, snapshot and restore in progress, search replica, node load awareness, target pool, deployment, remote-store migration, disk thresholds; then the allocators.

## Acceptance criteria

- AC-1: for every recorded case (`crates/stock-allocation/tests/fixtures/deciders.txt`, made by Java 3.10.0's own deciders of this scope over states with node attributes, hosts and IPs, cluster and index filters, awareness with forced values and excluded nodes, same-host checks, replicas before and after their primary is active, failed allocations below and at the retry limit), every decision Java made for a copy on a node (`canAllocate`, `canRemain` for assigned copies) and for a copy alone (`canAllocate`) is the same here: type, and in debug mode each decider's label, type and explanation, in Java's order.
- AC-2: without debugging, the first `NO` ends a decision; with debugging every decider's answer is kept (yes answers only in the `on` mode).
- AC-3: `Regex.simpleMatch` and `DiscoveryNodeFilters` (match under AND and OR, `_ip`, `_host_ip`, `_publish_ip`, `_host`, `_id`, `_name`, attributes, `_tier` keys dropped, printed form) match Java's.
- AC-4: crate coverage stays at or above 95% of lines; module size and layering checks pass.

Known limits: an unassigned info whose failure carries an exception prints without Java's stack trace. The filter's rule for replicas during a remote-store migration is left out, since such rounds are refused. Node filters and settings are re-read on every question; memoising them per round comes with the allocators. An awareness count skips a copy whose node lacks the attribute, where Java throws. Not recorded yet: search replicas and search nodes, the exclude-yes debug mode, filters in node settings, several keys in one filter group (unit tests only). Filter and list settings: a list-valued filter is joined with commas where Java tokenises its `[a, b]` form, any filter suffix is accepted where Java checks the namespace, and empty list items are dropped where Java keeps them.
