# oss-doc

A source and a mapping as the Lucene document OpenSearch indexes for it. Shared by the writer and the reader's tail overlay ([ADR 0019](../../docs/adr/0019-document-indexing-crate-below-reader-and-writer.md)).

## Owns
Index mappings (parse, merge, the `knn_vector` field the k-NN plugin keeps, `GET _mapping` form), a document read against a mapping, and the Lucene fields built from it: metadata, postings, norms, doc values, points and stored values.

## Depends on
`oss-rest` (its JSON tokenizer, for mappings), `chunkjson` (pull tokens, for documents) and lucene-rust's `lucene-index`, `lucene-codecs`, `lucene-analysis` and `lucene-engine` (its source ingest); its tests also use `lucene-search` and `lucene-store`. Never `oss-reader` or `oss-writer`.

## Entry points
`src/lib.rs`; `mapping::Mapping`, an index's mapping: `parse` from a request or descriptor, `merge` an update, `to_json`, refusing what this crate cannot index as unsupported ([spec](../../docs/specs/mappings/SPEC.md)); `document::parse`, a document read against a mapping ([ADR 0017](../../docs/adr/0017-mappings-and-documents-as-the-java-reads-them.md)); `lucene::Indexer`, the Lucene documents as OpenSearch writes them, each field registered through `lucene::FieldNumbers` ([spec](../../docs/specs/indexing/SPEC.md)); `fast::FastIngest`, lucene-rust's source ingest in front of the two, which reads a source against a plan of the fields already numbered and declines what it does not reproduce exactly ([spec](../../docs/specs/fast-source-ingest/SPEC.md)).

New Faiss HNSW binary encoders are refused because this writer has no binary
quantization. Historical descriptors load through `Mapping::from_descriptor`
and retain their existing full-float Lucene HNSW semantics; request parsing
cannot enable that historical exception. An old dynamic template cannot
materialize another binary-labelled field. See [the contract](../../docs/specs/knn-binary-encoder/SPEC.md).

Stored mappings retain omitted vector engine tokens and their method parameters
when unrelated fields change. The internal origin marker is not a stored
format; fixed-field echoes retain the stored interpretation. Fresh request
validation/defaults remain separate. See `docs/specs/knn-stored-engine-origin`.

New fields selecting Faiss HNSW, including an omitted method engine, are
refused because the writer has no native Faiss graph implementation. Select
`engine: lucene` explicitly for new HNSW fields. Methodless mappings retain
their existing behavior. Stored descriptors keep their historical labels and
Lucene graph format (a stock index's copy, `Mapping::from_stock`, writes the
k-NN plugin's faiss files instead: `docs/specs/stock-faiss-files`); updates may echo existing fields without gaining permission
to add another Faiss field. Legacy dynamic templates retain their existing
priority when kept, while new non-Faiss templates may follow them. Replacing
the list with a nonempty non-Faiss list needs no compatibility exception;
restoring a Faiss template is a new unsupported contract. The existing merge
treats `dynamic_templates: []` as omitted and retains the old list. Identical
echoes are no-ops; reordered semantic echoes may rewrite the descriptor at
GET1/PUT1, without rewriting vector files. Template comparison scratch is reserved lazily through
`Mapping::parse_update_with_reservation`. See [admission and migration](../../docs/specs/knn-faiss-hnsw-admission/SPEC.md).
