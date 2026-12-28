# Manager recordings

What OpenSearch 3.10.0's own classes write for the messages a cluster-manager-eligible node adds: `messages.txt` holds one row a line, a name and bytes in hex. Every message is read back through its `StreamInput` constructor and written again by the recorder, and the two must agree. Rows ending `_text` are UTF-8 text the Java builds (a refusal message, `DiscoveryNode.toString`). Nodes `m1` (cluster-manager role, 10.0.0.1:9300) and `r1` (data and ingest roles, one attribute, 10.0.0.7:9301) are the follower crate's.

`ManagerRecordings.java` is compiled against the 3.10.0 jars from Maven Central: `org.opensearch:opensearch`, `opensearch-core`, `opensearch-common` and `opensearch-x-content` 3.10.0, `lucene-core` 10.6.0, `log4j-api` 2.25.5, `jackson-core` 2.22.4. It is in package `org.opensearch.cluster.coordination`, beside the classes it records.

```bash
CP="$(ls jars/*.jar | tr '\n' ':')"
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-manager/tests/fixtures/ManagerRecordings.java
java -cp "$CP:out" org.opensearch.cluster.coordination.ManagerRecordings crates/stock-manager/tests/fixtures
```

`crates/stock-manager/tests/it/wire.rs` checks every row.
