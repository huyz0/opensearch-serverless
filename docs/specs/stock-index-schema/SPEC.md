# Stock shards on a Rust node: write by the index's settings

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), milestone M4 (a Rust data node holds stock index shards), a fix found in slice S6 ([stock-search](../stock-search/SPEC.md)). A stock copy held by a Rust node wrote with the mapping alone. A text field naming an analyzer of `index.analysis`, or a keyword field naming a normalizer, was refused on a Rust primary ("analyzer [x] is not available to this indexer"), and so was its replica's copy of the write. `index.codec` was ignored, and a vector field on an index without `index.knn: true` was written with a graph, where the k-NN plugin writes exact-only binary doc values.

## Change

- `crates/stock-engine/src/engine/schema.rs`: `Schema` is what a shard writes by: the mapping, the segment format (`WriterFormat`: stored-field codec, vector graphs or not) and the index's analyzers. Every way a `LocalShard` opens (create, open, open at the global checkpoint, skipping the translog) and a recovery target take one, and a reopen keeps it (`LocalShard::schema`). A bare mapping is still a schema, the serverless defaults.
- `crates/node/src/stock/stock_shards/schema.rs`: a copy's schema comes from its index's metadata in the applied state, read as it opens or starts a recovery: the mapping, `index.codec` read as the serverless writer reads it, `index.knn` (`true` only builds graphs, as the k-NN plugin), and the analyzers and normalizers `index.analysis` defines. Java changes none but the mapping while the index is open, so a copy holds them for life.
- `oss_doc::mapping::Mapping::from_stock`: the mapping a stock index's metadata stores, with a vector field on an index without graphs read as the exact-only field the k-NN plugin writes. The writer's mapping and the mapping a stock copy's new fields wait for (`cluster_growth`) both read so. The gate is shared with the writers of indices marked for a storage mode, which keep reading their mapping as a serverless one (`from_descriptor`), so a new field merges into the mapping they hold.
- `Schema` is passed explicitly to every opener; `Schema::new(mapping)` names the serverless defaults (default codec, graphs, built-in analyzers) where a caller wants them.

Not in this change:
- **Analysis Rust cannot build fails the copy.** A copy whose index's analysis settings do not build here fails its open, named, as a Java node fails a shard whose analyzers it cannot build. Java accepts some that Rust does not: components not ported, `*_path` resources (files in a Java node's config directory, which a Rust node does not have), and more than this node's analysis bounds. `index.max_ngram_diff` and `index.max_shingle_diff` are read on stock copies (AC-7); a serverless create refuses them, and `_analyze` with inline components still uses the defaults. Before this change such a copy opened and only writes naming the analyzer were refused, and an analyzer used only as a `search_analyzer` worked. Reading the two diff settings belongs with the shared analysis builder.
- **Byte and binary exact-only vectors** (`data_type: byte` or `binary` on an index without graphs) are refused by the mapping reader, so such an index's copy fails its open.
- **The vector engine with graphs.** At `index.knn: true` a field without a method is written as Lucene HNSW; Java's k-NN default engine is faiss. A field naming the Lucene engine is written as Java writes it.
- **Codecs.** `index.codec.compression_level` is not read (zstd at level 3) and `qat_*` codecs write the default stored-field format; Java reads either from each segment's own info.
- **Vector queries on a Rust copy** were not decoded from a Java coordinator when this shipped; [stock-vector-queries](../stock-vector-queries/SPEC.md) reads them, and the rig now runs them on both copies.
- Pinned analyzer modules (`ext_` analyzers) are a serverless feature and are not offered to stock indices.

## Acceptance criteria

- AC-1: a copy opened from the applied state indexes a text field with the analyzer its index defines: a term of the whole lowercased value matches, a word of it does not.
- AC-2: a shard reopened from its translog, and a recovery target replaying a source's operations, index them with the same analyzers; a copy recovered or reset keeps its schema.
- AC-3: the schema reads `index.codec` and `index.knn` (unset is exact-only), and the analyzers by name; analysis settings that do not build are refused by name.
- AC-4: on an index without graphs, vector fields are written as binary doc values with no vector dimension; with `index.knn: true`, as vectors. Segments record the stored-field mode `index.codec` names.
- AC-5: a stock mapping's vector field reads as exact-only without graphs and as a graph field with them; a method on an index without graphs does not read. The growth gate reads a stock copy's mapping so, and a marked index's as its writers do.
- AC-6: on the stock rig, an index with custom analyzers, a normalizer and `index.codec: best_compression`, written by one copy and recovered by the other, answers the same searches, gets and mget on Java and on Rust, both ways round (`rig_schema.py`). With `--vectors` on the bundle rig, the same with an exact-only and a graph (Lucene engine) vector field, and Java answers the same vector searches over the copy it wrote and over the copy it recovered from Rust's files.
- AC-7: a stock index's `index.max_ngram_diff` and `index.max_shingle_diff` bound its `ngram` and `shingle` definitions on a Rust copy as Java's do (a shingle filter that emits unigrams counts one more), the defaults (1 and 3) when unset; settings that hold only these define no analysis. A serverless create still refuses both keys (501), so a serverless index keeps the defaults.
