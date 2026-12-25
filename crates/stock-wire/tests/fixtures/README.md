# Stock 3.10.0 shard wire recordings

`bulk-get.txt` is what stock OpenSearch 3.10.0's own classes write for the shard bulk (`[s]`, `[s][p]`, `[s][r]` and the response), the shard get and multi-get, generic values and doc value formats, at version 3.10.0. Each row is `kind<TAB>description<TAB>hex`. A row whose description ends `;reread` is the same message read back by Java and written again, when that differs (an item read with the bulk's shard id writes its index thin).

`BulkGetRecordings.java` writes it. It needs, on the class path, the jars `org.opensearch:opensearch:3.10.0` names as compile dependencies, plus `opensearch-x-content`'s (jackson 3.2.4, snakeyaml-engine 3.1.1), from Maven Central or a mirror of it:

```bash
CP="$(ls jars/*.jar | tr '\n' ':')"
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/BulkGetRecordings.java
java -cp "$CP:out" org.opensearch.action.get.BulkGetRecordings > crates/stock-wire/tests/fixtures/bulk-get.txt
```

`crates/stock-wire/tests/bulk_get.rs` replays every row. Rows carry Java stack frames inside exceptions, so the recorder's own file and line numbers appear in them.

`nodes.txt` is what 3.10.0 writes for the nodes-level actions: the per-node info, stats, usage and hot threads requests, and the responses of a node holding no shard (each part, each `CommonStats` section alone and all together, the indices stats at each level, and whole responses). Every row was read back through its `StreamInput` constructor and written again to the same bytes. `NodesRecordings.java` writes it, with the same class path as above:

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/NodesRecordings.java
java -cp "$CP:out" org.opensearch.action.admin.cluster.node.stats.NodesRecordings > crates/stock-wire/tests/fixtures/nodes.txt
```

`crates/stock-wire/tests/nodes.rs` checks every row, and the nodes stats requests in the three-node recording; `tests/nodes_peer.rs` reads a Java node's `http` and `plugins` info (`http_info`, `plugins_info security`, `info_response java_http_plugins`).

`shard-lifecycle.txt` is what 3.10.0 writes for a shard copy's lifecycle: the shard started and shard failed reports (with and without a failure, and the stack-frameless `OpenSearchException` a Rust node sends), the gateway's per-node requests in their one-shard and batch forms, and the started shards and shard store answers (none, primary, with a replication checkpoint, with a store exception, batches with a null shard). Every row was read back and written again to the same bytes. `ShardLifecycleRecordings.java` writes it, with the same class path:

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/ShardLifecycleRecordings.java
java -cp "$CP:out" org.opensearch.cluster.action.shard.ShardLifecycleRecordings > crates/stock-wire/tests/fixtures/shard-lifecycle.txt
```

`crates/stock-wire/tests/shard_lifecycle/main.rs` checks every row; `tests/shard_lifecycle/live.rs` checks the shard started reports and the replica store listing in the three-node recording.

`index-settings.txt` is `indices:admin/settings/update` as a stock 3.10.0 cluster sent it between its nodes: `PUT settings-fx/_settings` with the two `index.routing.allocation.exclude.oss_storage_*` keys, sent to a node that was not the manager, recorded by `scripts/stock-rig/rig.py up --nodes 3 --record DIR` (frame 214 and its answer, the message after the frame's variable header, in hex). `crates/stock-wire/tests/index_settings.rs` checks both rows.
