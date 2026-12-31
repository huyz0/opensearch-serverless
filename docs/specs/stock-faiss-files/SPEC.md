# Stock shards on a Rust node: faiss fields write the k-NN plugin's files

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4. At `index.knn: true` a `knn_vector` field without a method, or with a faiss HNSW method, is written by Java as the k-NN plugin's `NativeEngines990KnnVectorsFormat`: Lucene flat vectors plus a native faiss index a field and segment (`<segment>_165_<field>.faiss`, `.faissc` beside a compound segment). A Rust copy wrote such a field as Lucene HNSW, so a Java copy that recovered a Rust copy's files found no native file and searched those segments exactly ([stock-index-schema](../stock-index-schema/SPEC.md), gap "Native faiss files from a Rust copy").

Decision (two independent reviews and a tie-break, brief `stock-mode/m4-faiss-files-options.md` in the project files): Rust copies write the plugin's files (option A), with no new switch (stock shards stay behind the node-local `serverless.node.stock_shards` opt-in), and a native index for every segment of 16 or more vectors, close to Java's default `index.knn.advanced.approximate_threshold` of 0, under which Java builds one for every segment (honouring a non-default threshold is left for later). Rejected: Java rebuilding the files (needs a Java change, a full-history recovery or a `_forcemerge`), converting files at recovery time (breaks the recovery diff), and leaving the exact fallback.

## Change

- `oss_doc::mapping::Mapping::from_stock` marks the mapping (`writes_stock_vectors`). On such a mapping, `crates/doc/src/lucene/stock_faiss.rs` picks the fields Java writes natively (float faiss HNSW with the `flat` encoder, no model, `mode` or `compression_level`, in `l2`, `cosinesimil` or `innerproduct`) and routes them to lucene-rust's `KnnVectorsFormat::faiss_stock_hnsw(m, ef_construction, ef_search)`, with the `FieldInfo` attributes the plugin's `FaissFieldStrategy` gives the field: `data_type`, `dimension`, `engine`, `knn_field`, `parameters` (the library parameters JSON) and `spaceType`. Java's `KNNWeight` reads the engine and space from these, and finds the file by them. Every other field keeps the Lucene HNSW graph, as before; a serverless mapping is unchanged.
- lucene-rust: a stock faiss HNSW index records the mapped `ef_search` (`hnsw.efSearch`, 100 unless mapped), as Java's does; the plugin's reader searches with it when a query names none. A reader of the plugin's per-field files walks an HNSW index with at least that beam, so a Rust copy searches a faiss field, its own files or Java's, as widely as Java does.
- The lucene-rust pin moves to a main that has both; one reader call (`LatLonPointDistanceQuery` accessors) follows its API.

Not in this change:
- A Rust segment of fewer than 16 vectors gets no native file (lucene-rust's floor), where Java builds one at threshold 0; Java searches such a segment exactly, with the same hits.
- Java normalizes a faiss cosine field's vectors before they reach the flat vectors file; a Rust copy keeps them as sent and normalizes only into the faiss index. A Java copy that merges Rust-written segments builds its faiss index from the stored vectors, so cosine ranking on such merged segments can differ. Follow-up: normalize on stock mappings at write time.
- An index created before 2.12 defaults `ef_search` and `ef_construction` to 512 on Java; a Rust copy records the 3.x default of 100.
- Java also writes native files for byte, binary, model, `mode` and `compression_level` faiss fields; a Rust copy keeps the Lucene HNSW graph for those, which a Java copy searches exactly, as before.
- `index.knn.advanced.approximate_threshold` is honoured, live, as the plugin does (AC-5), with one difference: a segment of fewer than 16 vectors never gets a native index, even under the default 0, and is searched exactly. Decision (two reviews and a tie-break, brief `stock-mode/m4-approx-threshold-options.md`): the threshold is a writer setting that a copy follows as the applied state changes it, within one upkeep pass (a second).
- Segments a Rust copy wrote before this change keep their Lucene HNSW graphs until a merge replaces them.
- Stock 3.10.0's faiss cosine search found 9 of `k: 10` on the rig's data, over its own files as over Rust's; Rust finds the same 9 and the true tenth.

## Acceptance criteria

- AC-1: a stock shard writes a faiss field (default method, cosine default, explicit method with its own `m`, `ef_construction`, `ef_search`) as one `.faiss` a field and segment whose faiss index records the mapped `ef_search` and every document, and the field's `FieldInfo` attributes equal those stock 3.10.0 wrote for the same mapping, key by key (less the per-format suffix). A lucene-engine field and a byte field keep their Lucene format.
- AC-2: a reopened shard keeps writing the plugin's format.
- AC-3: on the bundle rig, an index of faiss fields in `l2`, `cosinesimil` and `innerproduct` written by Rust and recovered by Java leaves Java's copy holding a native file per field; Java answers the same vector searches over it as over the copy it wrote itself, and runs every unfiltered `knn` search of Rust's files through faiss (the k-NN plugin's `graph_query_requests` count rises), not exactly; the copies answer the same searches both ways round.
- AC-4: lucene-rust records the mapped `ef_search` in a stock index, keeps it through a merge, and walks a stock index with at least the recorded beam.
- AC-5: a stock copy writes no `.faiss` file for a flushed or merged segment whose field has fewer vectors than `index.knn.advanced.approximate_threshold`, nor for any segment under `-1`; it reads the setting when it opens, follows a change on the open copy, and keeps it on a reopen. An unset or out-of-range value (outside -1 to 2147483645) counts as the default 0.
