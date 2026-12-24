# Coordination recordings

What OpenSearch 3.10.0's own coordination classes write: `messages.txt` holds one message a line, a name and its bytes in hex. Every message is read back through its `StreamInput` constructor and written again by the recorder, and the two must agree. Nodes are `m1`, `m2` (cluster-manager role) and `r1` (data and ingest roles, one attribute), at 10.0.0.x. `state_full_raw` and `state_diff_raw` are a three-node state of cluster `stock` (term 7, versions 31 and 32) and the diff removing `m2`; `publish_full`, `publish_diff` and `validate_compressed` are the `BytesTransportRequest`s a manager sends for them (deflate, `DFL\0`), `validate_plain` the pre-2.9 uncompressed join validation. The last four rows are exceptions as `writeException` writes them, without stack traces.

`CoordinationRecordings.java` is compiled against the 3.10.0 jars from Maven Central: `org.opensearch:opensearch`, `opensearch-core`, `opensearch-common` and `opensearch-x-content` 3.10.0, `lucene-core` 10.6.0, `log4j-api` 2.25.5, `jackson-core` 2.22.4. It is in package `org.opensearch.cluster.coordination` to reach the package-private requests.

```bash
CP="$(ls jars/*.jar | tr '\n' ':')"
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-coordination/tests/fixtures/CoordinationRecordings.java
java -cp "$CP:out" org.opensearch.cluster.coordination.CoordinationRecordings crates/stock-coordination/tests/fixtures
```

`crates/stock-coordination/tests/it/wire.rs` checks every row.
