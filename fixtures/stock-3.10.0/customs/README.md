# Cluster-state customs, stock 3.10.0

Wire bytes of each `Metadata.Custom` and `ClusterState.Custom` as a stock
OpenSearch 3.10.0 node writes them. `oss-stock-cluster-state`'s
`src/customs/fixture_tests.rs` decodes each, writes it back byte for byte, and
applies each diff to the custom before it.

## Files

- `metadata/<name>/` and `cluster/<name>/`: `full-<v>.bin` is the custom's
  `writeTo` in cluster state version `v`, written when it changed;
  `diff-<a>-<b>.bin` is `custom_b.diff(custom_a).writeTo`, the bytes a
  cluster state diff carries for it. A custom present before the recorder
  listened has no full file before its first diff; it was the empty custom.
- `registry.tsv`: every name in the node's `NamedWriteableRegistry`, by
  category, with every bundled plugin installed.

## How they were recorded

1. The node: the 3.10.0 Linux x64 bundle from `artifacts.opensearch.org`,
   SHA-256 `e3ad22d05a31d4661a98ded82a9f80928dbc1f2d551458e50789eb3dd05fcdda`,
   with all its bundled plugins, `plugins.security.disabled: true`,
   `path.repo` set, `node.attr.zone: zone-a` and
   `cluster.routing.allocation.awareness.attributes: zone`, one node, run as a
   non-root user.
2. The recorder: `tools/` holds a plugin whose cluster state listener writes
   each changed custom and its diff to `/tmp/customs-fixtures`, and the
   registry names. Build it against the node's jars with `--release 21`
   (the node runs on the JDK it finds), zip the jar with
   `plugin-descriptor.properties` and `plugin-security.policy`, and install it
   with `bin/opensearch-plugin install --batch file://...`.
3. `tools/scenario.sh` drives the node: repositories, ingest and search
   pipelines, stored scripts, component and composable templates, data
   streams, weighted routing, snapshots, a clone, a restore, a snapshot
   delete, a repository cleanup, and index deletes for the graveyard.
4. Customs a one-node cluster cannot create from REST (`decommissionedAttribute`
   needs a cluster-manager node in the zone; `view`, `deployment` and
   `queryGroups` have no REST API in the bundle) are written by the 3.10.0
   classes themselves: `tools/fixture/Synth.java`, run with the bundle's
   `lib/*` on the class path, writes three values of each and the diffs
   between them. `tools/fixture/SynthTasks.java`, run with the bundle's
   `lib/*` and `plugins/opensearch-cross-cluster-replication/*` on the class
   path, writes `persistent_tasks` values holding every task params and state
   the bundle registers (cross-cluster replication's), since a one-node
   cluster has no leader to replicate from. `tools/fixture/SynthReplication.java`,
   on the same class path, writes the plugin's `replication_metadata` and
   `bulk_replication_task` values for the same reason. `tools/fixture/SynthPlugins.java`,
   with `plugins/opensearch-security/*` and `plugins/opensearch-knn/*` on the
   class path, writes the `security` and `opensearch-knn-blocked-models`
   values: the rig runs with security disabled, and k-NN blocks a model only
   while deleting a trained one.

A new OpenSearch version is a new directory recorded the same way.
