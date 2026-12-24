# Stock 3.10.0 shard wire recordings

`bulk-get.txt` is what stock OpenSearch 3.10.0's own classes write for the shard bulk (`[s]`, `[s][p]`, `[s][r]` and the response), the shard get and multi-get, generic values and doc value formats, at version 3.10.0. Each row is `kind<TAB>description<TAB>hex`. A row whose description ends `;reread` is the same message read back by Java and written again, when that differs (an item read with the bulk's shard id writes its index thin).

`BulkGetRecordings.java` writes it. It needs, on the class path, the jars `org.opensearch:opensearch:3.10.0` names as compile dependencies, plus `opensearch-x-content`'s (jackson 3.2.4, snakeyaml-engine 3.1.1), from Maven Central or a mirror of it:

```bash
CP="$(ls jars/*.jar | tr '\n' ':')"
javac -proc:none -nowarn -cp "$CP" -d out crates/stock-wire/tests/fixtures/BulkGetRecordings.java
java -cp "$CP:out" org.opensearch.action.get.BulkGetRecordings > crates/stock-wire/tests/fixtures/bulk-get.txt
```

`crates/stock-wire/tests/bulk_get.rs` replays every row. Rows carry Java stack frames inside exceptions, so the recorder's own file and line numbers appear in them.
