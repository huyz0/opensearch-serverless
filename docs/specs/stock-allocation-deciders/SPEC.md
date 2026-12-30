# Stock shard allocation: deciders

Stock OpenSearch 3.10.0's allocation deciders in `oss-stock-allocation`, so a Rust cluster manager places shards where a Java one would. The decider set is built in two parts. This spec covers the first: the framework, every question a decider answers, and the deciders that need no cluster info or per-node shard counts. The routing core it builds on is [docs/specs/stock-allocation](../stock-allocation/SPEC.md).

## Scope

- `Decision` (`NO`, `THROTTLE`, `YES`; single with label and explanation, multi), `AllocationDeciders` (short-circuit on `NO` unless debugging, debug modes on and excluding yes), `RoutingAllocation` (the round's routing nodes, metadata, nodes, merged cluster settings, clock, shards ignored per node, debug mode, the round's memo of awareness values).
- Every `AllocationDecider` question: allocate on a node or alone, remain, rebalance a copy or at all, an index on a node, auto-expand to a node, force a primary (default: the decider's own no turned into yes), move away, move any shard, any shard to a node (these three stop at a no or a throttle). `RoutingAllocation.ignoreDisable`.
- Deciders, in `ClusterModule`'s order: `max_retry`, `resize` (split and clone sources), `replica_after_primary_active`, `rebalance_only_when_active`, `cluster_concurrent_recoveries`, `enable` (allocation and rebalance, index over cluster), `node_version` (replicas, relocating primaries, snapshot versions, segment replication), `snapshot_in_progress`, `restore_in_progress`, `filter` (cluster and index require/include/exclude, `DiscoveryNodeFilters`, `Regex.simpleMatch`), `awareness` (attributes, forced values, values of nodes the cluster exclude filter leaves out), `search_replica`, `same_shard` (node and same host).
- Explanations in Java's words, built only when the round debugs.

Later: cluster rebalance, concurrent rebalance, throttling, shards limit, node load awareness, target pool, deployment, remote-store migration, disk thresholds; then the allocators.

## Acceptance criteria

- AC-1: for every recorded case (`crates/stock-allocation/tests/fixtures/deciders.txt`, made by Java 3.10.0's own deciders of this scope over states with node attributes, hosts and IPs, cluster and index filters, awareness with forced values and excluded nodes, same-host checks, replicas before and after their primary is active, failed allocations below and at the retry limit, allocation and rebalance switches, relocations under a recovery cap, nodes of two versions, snapshot restores, restores running and failed, splits (one and two source shards) and clones, search replicas on search nodes, a snapshot in progress), every decision Java made for each question above, for every copy, index and data node, is the same here: type, and in debug mode each decider's label, type and explanation, in Java's order.
- AC-2: without debugging, the first `NO` ends a decision (any no or throttle for the move and any-shard questions); with debugging every decider's answer is kept (yes answers only in the `on` mode).
- AC-3: `Regex.simpleMatch` and `DiscoveryNodeFilters` (match under AND and OR, `_ip`, `_host_ip`, `_publish_ip`, `_host`, `_id`, `_name`, attributes, `_tier` keys dropped, printed form) match Java's.
- AC-4: crate coverage stays at or above 95% of lines; module size and layering checks pass.

Known limits: an unassigned info whose failure carries an exception prints without Java's stack trace. The filter's rule for replicas during a remote-store migration is left out, since such rounds are refused. Node filters and settings are re-read on every question; memoising them per round comes with the allocators. An awareness count skips a copy whose node lacks the attribute, where Java throws. The no-debug check of AC-2 re-encodes the rule; the recording keeps only the type. Not recorded yet: the exclude-yes debug mode, filters in node settings, several keys in one filter group (unit tests only). Filter and list settings: a list-valued filter is joined with commas where Java tokenises its `[a, b]` form, any filter suffix is accepted where Java checks the namespace, and empty list items are dropped where Java keeps them.
