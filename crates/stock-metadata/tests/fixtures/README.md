# Delete recordings

What OpenSearch 3.10.0's `MetadataDeleteIndexService.deleteIndices` makes of a cluster state, before the reroute its task runs after. `DeleteRecordings.java` builds each case's state from the recorded single-node state `state-14.bin` of `oss-stock-cluster-state`'s fixtures, runs the delete, and writes one row per case to `delete.txt`: `case`, the state before (hex of its transport bytes), the indices asked (`name/uuid`, comma separated), the graveyard cap, then `ok:<hex of the state after>` or `err:<Class>:<message>` with `|<CauseClass>:<cause message>` when the exception has a cause, then the exception's `opensearch.index` and `opensearch.index_uuid` as `name/uuid`, or `-`. The recorder runs a copy of `deleteIndices` up to its reroute (the real service's constructor needs a `ClusterService`); check the copy against the jar's bytecode (`javap -c`) when the version changes. Tombstones carry Java's clock; `tests/recorded.rs` takes the time from the newest one.

It is compiled against the jars of the minimal 3.10.0 distribution (`python3 scripts/stock-rig/rig.py up` fetches them):

```bash
CP="$(ls target/stock-rig/install/min-3.10.0/lib/*.jar | tr '\n' ':')"
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-metadata/tests/fixtures/DeleteRecordings.java
java -cp "$CP:out" org.opensearch.cluster.metadata.DeleteRecordings \
  crates/stock-cluster-state/tests/fixtures/3.10.0/single-node/state-14.bin \
  > crates/stock-metadata/tests/fixtures/delete.txt
```
