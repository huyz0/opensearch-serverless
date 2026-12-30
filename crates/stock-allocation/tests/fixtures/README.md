# Allocation recordings

What OpenSearch 3.10.0's own `AllocationService` makes of given cluster states, with allocators that place nothing, so each case shows the routing core alone. `allocation.txt` holds one block per case: `case` and its name, `op` (`started`, `failed` or `dead`), one `arg` line per started copy (`started index shard allocation-id`), failed copy (`failed index shard allocation-id stale(0|1) message`) or stale id (`stale index shard allocation-id`), the state `before` and `after` in hex at wire 3.10.0, `millis` (the wall clock around the call: new unassigned times fall inside it), and `end`. A `dead` case's state before already lacks the departed nodes; the call is `disassociateDeadNodes(state, false, ...)`. Every state before was written and read back first, as a node that received it holds it (unassigned times reset to the reader's clock). Java shuffles the unassigned copies at the start of each round, so no case has two unassigned copies of one shard whose order could change. Allocation ids Java drew at random during a round (a reinitialized replica, a restarted relocation) are compared as `NEW`.

`AllocationRecordings.java` builds the states (copies by hand through the package's constructors, allocation ids fixed through reflection) and is compiled against the 3.10.0 jars from Maven Central: `org.opensearch:opensearch`, `opensearch-core`, `opensearch-common`, `opensearch-x-content` and `opensearch-telemetry` 3.10.0, `lucene-core` 10.6.0, `log4j-api` 2.25.5, `tools.jackson.core:jackson-core` and the `tools.jackson.dataformat` smile, yaml and cbor jars 3.2.4, `org.snakeyaml:snakeyaml-engine` 3.1.1. Run it with `-ea`, so Java checks each state is consistent.

```bash
CP="$(ls jars/*.jar | tr '\n' ':')"
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-allocation/tests/fixtures/AllocationRecordings.java
java -ea -cp "$CP:out" org.opensearch.cluster.routing.AllocationRecordings crates/stock-allocation/tests/fixtures
```

`crates/stock-allocation/tests/it/recorded.rs` checks every case.

## Decider recordings

`deciders.txt` holds what 3.10.0's deciders (all of `ClusterModule`'s but the disk thresholds) (in `ClusterModule`'s order, built from the state's cluster settings) answer for every copy, index and data node of each recorded state: `case` and its name, the state `before` in hex, then one `a` line per question (`alone`, `allocate`, `remain`, `move_away`, `rebalance`, `force` for a copy; `index_on`, `expand` for an index on a node; `round_rebalance`, `move_any`, `any_to_node`; then index or `-`, shard and the copy's place in its shard's list (-1 when no copy), the node or `-`; the type without debugging, then with) A question Java's own assertions forbid (allocating a started copy elsewhere) is left out. Each is followed by one `d` line per answer kept while debugging (label, type, explanation), and `end`. `DeciderRecordings.java` makes it, compiled with `AllocationRecordings.java`; `ClusterSettings` also needs `lucene-join` 10.6.0, `opensearch-cli`, `opensearch-geo`, `opensearch-compress` 3.10.0 and `zstd-jni` 1.5.7-6 on the class path.

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-allocation/tests/fixtures/AllocationRecordings.java crates/stock-allocation/tests/fixtures/DeciderRecordings.java
java -ea -cp "$CP:out" org.opensearch.cluster.routing.DeciderRecordings crates/stock-allocation/tests/fixtures
```

## Balancer recordings

`balancer.txt` holds rounds of 3.10.0's `AllocationService` with the stock deciders (all but the disk thresholds), `BalancedShardsAllocator` and a no-op gateway, in `allocation.txt`'s block format with one more op, `reroute`. Cases that chain rounds (`fail_replica` then `after_failed_replica`) start each from the state the last one made. Java draws its shuffles from `Randomness.get()`, which under the test framework's class asks `com.carrotsearch.randomizedtesting.RandomizedContext`; `RandomizedContext.java` here stands in for it with a linear congruential generator reseeded to 42 before every call, which `oss_stock_allocation::Lcg::new(42)` replays. `BalancerRecordings.java` makes it, on the class path of the decider recordings.

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-allocation/tests/fixtures/{RandomizedContext,AllocationRecordings,DeciderRecordings,BalancerRecordings}.java
java -ea -cp "$CP:out" org.opensearch.cluster.routing.BalancerRecordings crates/stock-allocation/tests/fixtures
```

`crates/stock-allocation/tests/it/balancer.rs` checks every round.

## Gateway recordings

`gateway.txt` holds scenarios of 3.10.0's `ShardsBatchGatewayAllocator` in batch mode beside the stock deciders and `BalancedShardsAllocator`, one allocator living through each scenario. Each step is a block in the balancer's format, named `scenario/step`, with ops `reroute`, `started`, `failed`, `dead` and `answer`, and three more kinds of line: `batch` (each batch id Java drew during the step, in the order drawn, kept or not), `fetch` (each transport `list` call: kind, batch, the call's number in the scenario, the nodes asked, then each shard as `index/uuid/id=data-path`) and `reroutes` (how many reroutes the step asked for). An `answer` step has no states: its `arg call N` names the call answered, then one `arg node HEX` per answering node (its `NodeGatewayStartedShardsBatch` at wire 3.10.0) or `arg store HEX` (its `NodeStoreFilesMetadataBatch`), or `arg failed NODE RETRYABLE(0|1)`. `GatewayRecordings.java` makes it: the transport actions are subclasses created without their constructors whose `list` records the call, and an answer step hands the recorded listener canned answers (a timeout for a retryable failure). Batch ids are time-based, so their order of drawing comes from the sequence number inside them.

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-allocation/tests/fixtures/{RandomizedContext,AllocationRecordings,DeciderRecordings,BalancerRecordings,GatewayRecordings}.java
java -ea -cp "$CP:out" org.opensearch.cluster.routing.GatewayRecordings crates/stock-allocation/tests/fixtures
```

`crates/stock-allocation/tests/it/gateway_recorded.rs` replays every scenario through one `GatewayCache`, with Java's batch ids.
