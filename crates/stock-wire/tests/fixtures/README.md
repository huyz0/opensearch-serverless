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

`delete-index.txt` is `indices:admin/delete`'s request as stock 3.10.0's own `DeleteIndexRequest` writes it (the defaults, a forwarded one with its own time-outs and options, one with no wait for acks), recorded by `DeleteIndexRecordings.java` against the jars of the minimal distribution, each read back and written again by Java; `crates/stock-wire/tests/index_delete.rs` checks every row.

`index-settings.txt` is `indices:admin/settings/update` as a stock 3.10.0 cluster sent it between its nodes: `PUT settings-fx/_settings` with the two `index.routing.allocation.exclude.oss_storage_*` keys, sent to a node that was not the manager, recorded by `scripts/stock-rig/rig.py up --nodes 3 --record DIR` (frame 214 and its answer, the message after the frame's variable header, in hex). `crates/stock-wire/tests/index_settings.rs` checks both rows.

`mapping.txt` is `indices:admin/mapping/auto_put` and `indices:admin/mapping/put` as a stock 3.10.0 cluster sent them, recorded by `scripts/stock-rig/rig.py up --nodes 3 --record DIR` (manager `stock-2`): index `map-fx` with keyword `a` and its shard on `stock-0`; `PUT map-fx/_doc/1 {"a":"x","n":5,"o":{"s":"t"}}` on `stock-0` (its auto_put and the answer `false`, frames 358 and 363), then on `stock-1` `PUT map-fx/_mapping` adding keyword `k` (frames 370 and 381, answer `true`) and changing `a` to long with `?timeout=5s&cluster_manager_timeout=7s` (frame 382, refused). Each row is the message after the frame's variable header, in hex. `crates/stock-wire/tests/mapping.rs` checks every row.

`recovery.txt` is what 3.10.0 writes for peer recovery and the replicated syncs: every `internal:index/shard/recovery/*` request and answer (a start with an empty store and one relocating with files, files info, first and last file chunks, clean files, prepare, translog operations of every kind with retention leases and with none, their answer, finalize, reestablish, and a relocation's primary context with its routing table), the global checkpoint sync (bare and wrapped for the replica phase), both retention lease syncs, the resync (every operation kind, none, and wrapped for the replica phase) and `ReplicationResponse` with and without a failure. Every row was read back and written again to the same bytes; a message holding a map (a store snapshot, a primary context) is recorded as read back once, so its order is the one Java's reader gives. `RecoveryRecordings.java` writes it, with the same class path:

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/RecoveryRecordings.java
java -cp "$CP:out" org.opensearch.indices.recovery.RecoveryRecordings > crates/stock-wire/tests/fixtures/recovery.txt
```

`crates/stock-wire/tests/recovery.rs` checks every row and builds the messages a Rust node sends from values; `tests/recovery_live.rs` replays the four peer recoveries and five global checkpoint syncs of the three-node recording.

`cluster-health.txt` is `cluster:monitor/health` as a stock 3.10.0 cluster sent it from a node that was not the manager, and the manager's answers, recorded by `scripts/stock-rig/rig.py up --nodes 3 --record DIR` around five `GET _cluster/health` calls (each row's description names the call): the message after the frame's variable header, in hex. `crates/stock-wire/tests/cluster_health.rs` reads every row and writes it back to the same bytes.

`pending-tasks.txt` is what 3.10.0 writes for `cluster:monitor/task`: the pending cluster tasks request (plain, and with a parent, a timeout and `local`) and its answer (empty, and two tasks, one executing and one with a non-ASCII source). Every row was read back and written again to the same bytes. `PendingTasksRecordings.java` writes it, with the same class path as above:

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/PendingTasksRecordings.java
java -cp "$CP:out" org.opensearch.action.admin.cluster.tasks.PendingTasksRecordings > crates/stock-wire/tests/fixtures/pending-tasks.txt
```

`crates/stock-wire/tests/cluster_tasks.rs` reads every row and writes it back.

`get-settings.txt` is what 3.10.0 writes for `indices:monitor/settings/get`: the get settings request (the defaults; the indices, options, name and parent `_cat/indices` sends; and `human`, `include_defaults` and `local` set) and its answer (empty, and two indices, one with a null, a list and plain values, one non-ASCII name with no settings). Every row was read back and written again to the same bytes. `GetSettingsRecordings.java` writes it, with the same class path as above:

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/GetSettingsRecordings.java
java -cp "$CP:out" org.opensearch.action.admin.indices.settings.get.GetSettingsRecordings > crates/stock-wire/tests/fixtures/get-settings.txt
```

`crates/stock-wire/tests/get_settings.rs` reads every request row and writes it back, and writes every answer row from its parts.

`cluster-state.txt` is what 3.10.0 writes for `cluster:monitor/state`: the cluster state request (everything; the metadata of one index with a parent and a timeout; the routing of a pattern; nodes and blocks; nodes with an index named, which nothing resolves; customs; nothing; and a wait for a metadata version with `local`) and the answer a manager builds for each over the recorded state `single-node/state-14.bin` of `oss-stock-cluster-state` (`TransportClusterStateAction.buildResponse`, copied as it is private), plus the answer to a wait that ran out. No recorded state holds a state custom, so the customs answer checks only that none are added. Every request was read back and written again to the same bytes; every answer was read back whole (a rebuilt metadata writes its hash maps in another order, so an answer is compared as a value, not as bytes). `ClusterStateRecordings.java` writes it, with the same class path as above:

```bash
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/ClusterStateRecordings.java
java -cp "$CP:out" org.opensearch.action.admin.cluster.state.ClusterStateRecordings \
  crates/stock-cluster-state/tests/fixtures/3.10.0/single-node/state-14.bin > crates/stock-wire/tests/fixtures/cluster-state.txt
```
