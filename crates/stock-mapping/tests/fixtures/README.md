# Mapping recordings

What OpenSearch 3.10.0's own `MapperService` makes of a mapping and its updates, as `MetadataMappingService`'s put mapping task runs them. `cases.txt` holds one block per case: `case` and its name, optional `settings` (index settings as JSON, over one shard and no replicas created on the current version), an optional `existing` mapping the index holds, one or more `update` lines applied in order (each successful one becomes the next existing mapping), and `end`. An `update!` is one the port refuses as unsupported; Java's answer is still recorded and the port must refuse it by name.

`MappingRecordings.java` builds a `MapperService` per case (the analysis-common module's analyzers and the mapper-extras module's types loaded, as in the minimal distribution) and writes `recorded.txt`: per case, `existing_out` (the existing mapping as Java recovers and writes it, or `existing_error`), then per update `merged 1|0 <json>` (the merged `mappingSource()`, and whether it differs from the one before) or `error <SimpleClassName> <message>` with backslash, newline and tab escaped. Each update is parsed, merged with the existing mapper without validation, then merged for real with `MAPPING_UPDATE`, as `applyRequest` does.

It is compiled against the jars of the minimal 3.10.0 distribution (`python3 scripts/stock-rig/rig.py up` fetches and checks it into `target/stock-rig/dist`; `lib/`, `modules/analysis-common/` and `modules/mapper-extras/`) and run on its bundled JDK with `-ea`:

```bash
D=target/stock-rig/dist/opensearch-3.10.0
CP="$(ls $D/lib/*.jar $D/modules/analysis-common/*.jar $D/modules/mapper-extras/*.jar | tr '\n' ':')"
$D/jdk/bin/javac -proc:none -nowarn -cp "$CP" -d out crates/stock-mapping/tests/fixtures/MappingRecordings.java
$D/jdk/bin/java -ea -cp "$CP:out" org.opensearch.index.mapper.MappingRecordings crates/stock-mapping/tests/fixtures
```

`crates/stock-mapping/src/recorded_tests.rs` replays every case.
