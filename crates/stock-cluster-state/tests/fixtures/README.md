# Cluster-state fixtures

Wire bytes of cluster states and diffs written by a stock OpenSearch 3.10.0
node. The tests in `tests/fixtures.rs` decode each one, write it back byte for
byte, and apply each diff to the state it was made from; `tests/fuzz.rs`
truncates and corrupts them.

## Files

`3.10.0/single-node/state-<v>.bin` is `ClusterState.writeTo` of state version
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

A new OpenSearch version is a new directory recorded the same way, not an edit
of these files.
