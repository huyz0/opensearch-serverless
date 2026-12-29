# Vector queries from a Java coordinator

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), item 5: a search of a shard held by Rust answers as the same shard on Java does. A Java coordinator sends a shard's query as `QueryBuilder` objects, and the Rust reader of those refused the k-NN plugin's `knn` query and `script_score`, so a vector search failed every Rust-held copy (stock or hybrid) with "a query [knn] is not supported". Found by [stock-index-schema](../stock-index-schema/SPEC.md)'s rig.

## Change

- `crates/transport/src/actions/search_shard/query_knn.rs`: reads, as k-NN 3.10.0.0 and OpenSearch 3.10.0 write them (`KNNQueryBuilderParser.streamInput`, `ScriptScoreQueryBuilder(StreamInput)`, `Script(StreamInput)`):
  - `knn`: the field, the vector, `k`, the `filter` query, `ignore_unmapped`, `max_distance`, `min_score`, `method_parameters` (`ef_search` and `nprobes`; engine parameters, which Java's REST parser never accepts, are refused by name), `rescore` (oversample factor, enabled), `expand_nested_docs` and the radial `size`.
  - `script_score`: the inner query, an inline script (language, source, options, params as generic values: strings, numbers, booleans, lists and maps) and `min_score`. A stored script is refused by name. Generic values count against a bound of 65,536 a request (room for a 16,000-dimension `knn_score` vector four times), so what a request decodes stays bounded however few bytes each value takes.
- `crates/node/src/search_shard_action/convert.rs`: both become the JSON a REST search carries (`knn` under its field, `script_score` with its script), so the reader runs what its REST parser runs and refuses what that refuses. The radial `size` is the request's `size` (a recorded `from: 2, size: 3` search sends 3, its shard window 5); the shard's collector keeps its window, so it is not repeated. `rescore: true` crosses as the factor 1.0 and converts so.

## Acceptance criteria

- AC-1: each recorded 3.10.0 shard request (`fixtures/search-shard/java-knn-requests-3.10.0.txt`, taken by the stock rig's recorder from a Java coordinator: `knn` with defaults, with a filter, boost and name, with method parameters, radial by distance and by score, with rescore (a factor, `true`, `false`), with `ignore_unmapped`, radial with `from`, inside a `bool`; `script_score` with `knn_score`, plain, with boost and name, and filtered with `min_score`) reads whole into the values it carries.
- AC-2: each, and each option and script param kind not recorded, converts to what the reader's parser makes of the same query's REST JSON.
- AC-3: a stored script, a generic value kind outside those listed, generic values past their count bound or nesting, engine method parameters, and a vector longer than the request's bytes allow are refused by name.
- AC-5: a `knn_score` script's `min_score` keeps the documents whose boosted score reaches it, as `ScriptScoreQuery`'s `MinScoreScorer` over `score * boost` does, on exact-only fields and on graph fields, the total counting only those. The boost is the one in effect when the query runs (enclosing boosts too, repeated clauses' boosts summed as Lucene's rewrite does), and on a graph field the walk still keeps every document, so the floor never makes the script approximate. A NaN floor keeps nothing (`crates/search/src/knn/exact.rs`, `knn/radial.rs`; it was refused before).
- AC-4: on the bundle rig, `knn` and `script_score` searches pinned to a Rust copy answer as the Java copy of the same shard does, both ways round (`docs/specs/stock-index-schema/rig_schema.py --vectors`).

## Gaps

- **Script `options`** reach the reader as JSON, whose script parser takes no `options` field, so a script sent with options is refused. Java's `knn_score` takes none.
