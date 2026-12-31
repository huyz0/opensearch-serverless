# Cluster-state fixtures

Wire bytes of cluster states and diffs written by a stock OpenSearch 3.10.0
node. The tests in `tests/fixtures.rs` decode each one, write it back byte for
byte, and apply each diff to the state it was made from; `tests/fuzz.rs`
truncates and corrupts them.

## Files

`3.10.0/<set>/state-<v>.bin` is `ClusterState.writeTo` of state version
`v`. `diff-<a>-<b>.bin` is `stateB.diff(stateA).writeTo`, the bytes a cluster
manager publishes. `diff-0-1` is made from the node's initial empty state,
which is not recorded, so it is checked for a byte-for-byte write only.

## How they were recorded

1. The node: the 3.10.0 Linux x64 bundle from `artifacts.opensearch.org`,
   SHA-256 `e3ad22d05a31d4661a98ded82a9f80928dbc1f2d551458e50789eb3dd05fcdda`,
   with its bundled plugins moved out of `plugins/`, so the state carries only
   core customs.
2. The recorder: `recorder/` is a plugin whose cluster-state listener writes
   every applied state, and its diff from the state before, to
   `/tmp/state-fixtures`. Build it against the node's own jars:

   ```bash
   javac -cp 'opensearch-3.10.0/lib/*' -d out recorder/fixture/StateRecorderPlugin.java
   jar cf state-recorder.jar -C out fixture
   zip -j state-recorder.zip state-recorder.jar recorder/plugin-descriptor.properties \
     recorder/plugin-security.policy
   opensearch-3.10.0/bin/opensearch-plugin install --batch file://$PWD/state-recorder.zip
   ```

3. Run one node (`discovery.type: single-node`, as a non-root user), then:
   create `logs` (2 shards, 1 replica, a `msg` text mapping); create `metrics`
   (1 shard, 2 replicas, alias `m` with a filter, routing and write index);
   add a field to the `logs` mapping; set a persistent and a transient cluster
   setting; put legacy template `t1`; close `metrics`; set
   `index.blocks.write` on `logs`; delete `metrics`. States 1 to 16 cover
   these steps: the empty cluster, indices with unassigned replicas, a
   mapping update, aliases, templates, a closed index, index blocks and an
   index graveyard entry.

## Three nodes

`3.10.0/three-nodes/` was recorded the same way from three nodes of the same
bundle (`n1` to `n3`, HTTP 9251 to 9253, transport 9351 to 9353,
`cluster.initial_cluster_manager_nodes: [n1, n2, n3]`, 512 MiB heap each,
`-Dfixture.dir=/tmp/state-fixtures/n<i>`), keeping `n1`'s files. Steps:

1. Create `logs` (2 shards, 1 replica) and wait for green: started replicas.
2. Set `cluster.routing.allocation.exclude._name: n3`, wait for no
   relocating shards, then clear it: shards relocate off `n3` and back.
3. Create `ro-000001` with write alias `ro`, index two documents, and roll
   over with `max_docs: 1`, `max_age: 1ms` and `max_size: 1b`: a rollover
   info holding all three conditions.
4. Create `broken` (1 shard, no replica, required on `n2`), index a
   document, close it, delete its translog files on disk, and open it: the
   shard fails recovery five times and stays `ALLOCATION_FAILED` with a
   `RecoveryFailedException` chain.
5. Stop `n3`, the elected cluster manager: replicas unassigned `NODE_LEFT`,
   and a new cluster manager elected.

`n1` joined at version 2, so `diff-0-2` is written back only. When the
cluster manager left, `n1` applied a local state with no cluster manager
under the same version and uuid as the last published one, and the recorder
wrote it over `state-50.bin`; `diff-49-50` made the published state, not that
one, so it is left out.

A new OpenSearch version is a new directory recorded the same way, not an edit
of these files.

`resolve/resolve.txt` is what 3.10.0's own `IndexNameExpressionResolver` resolves 26 expression lists to under 14 `IndicesOptions`, with and without data streams, over one fixed state, and 5 lists over a state with no index (rows marked `empty:`) (open and closed indices under one alias, a hidden alias, a hidden index, a frozen index, a data stream). `resolve/ResolveRecordings.java` writes it, against the 3.10.0 jars (`target/stock-rig/install/min-3.10.0/lib` after a rig run):

```bash
CP="$(ls target/stock-rig/install/min-3.10.0/lib/*.jar | tr '\n' ':')"
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-cluster-state/tests/fixtures/resolve/ResolveRecordings.java
java -cp "$CP:out" org.opensearch.cluster.metadata.ResolveRecordings > crates/stock-cluster-state/tests/fixtures/resolve/resolve.txt
```

`tests/resolve.rs` builds the same state and checks every row.
