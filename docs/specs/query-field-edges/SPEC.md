# Query fields: typed objects, `_source`, and radial `knn` read as text

## Serves

The three gaps the review of [query-percolate-extract](../query-percolate-extract/SPEC.md) part D left open, and a wider one found while closing them. Invariant: I-13 (REST matches OpenSearch 3.10.0).

## Change

- **Typed objects:** a mapping field `{"type":"object"}` is an object, as `ObjectMapper.TypeParser` reads it, with or without `properties` or `enabled: false`. The reader read it as a leaf of an unsearchable type, so `exists` on it, and any query naming it, was refused. The mappings the writer serves name objects this way.
- **`exists` on an object** names every field under it (`newObjectFieldExistsQuery`). An object with none matches nothing in every field mode, since `getMappedField` returns an object without reading `fieldMapper`.
- **`_source`:** `term`, `terms` with values, and `exists` on `_source` are refused with `query_shard_exception` "The _source field is not searchable" (`SourceFieldType.termQuery` and `existsQuery`), in a search and in a stored percolator query. They matched nothing.
- **Radial `knn` under `index.percolator.map_unmapped_fields_as_text`:** a missing field read as text is found by `fieldMapper`, so `ignore_unmapped` does not apply and the query is refused as no `knn_vector`, as `KNNQueryBuilder.doToQuery` refuses it. It matched nothing.

## Acceptance criteria

- AC-1: a `{"type":"object"}` field, with sub-fields, with none, or disabled, is an object and no field; `exists` on one with sub-fields reads them, on one without matches nothing, in each field mode; a `term` on its name matches nothing in a search.
- AC-2: `term`, `terms` and `exists` on `_source` are refused with Java's message in each field mode, when a percolator query is stored and when a search runs.
- AC-3: a radial `knn` with `ignore_unmapped` over a missing field is refused as no `knn_vector` when missing fields read as text, and matches nothing otherwise.

## Test plan

- `crates/reader/src/unmapped_tests.rs` and `crates/reader/src/mapping_tests.rs`: each field mode.
- `crates/node/tests/percolator.rs`: end to end through the writer's check and a search.

## S3 request budget

None: query building only.

## Switch

None: each change matches Java and costs nothing.
