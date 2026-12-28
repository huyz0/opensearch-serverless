# oss-search

The search half of a shard: the search DSL, mappings as a search reads them, aggregations, fetch and the streamed response, over an open Lucene reader. It does not know where the shard's files live. `oss-reader` opens shards from the object store; other kinds open them from memory or a local disk ([ADR 0218](../../docs/adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md), [spec](../../docs/specs/core-search-extraction/SPEC.md)).

Document `_explain` rejects vector queries reached by its prepared-query visitor
before opening a shard, vector warming or ANN preparation. Direct reader callers
run the same check before preparing their already-open shard. It already refuses these explanations;
the earlier check can take precedence over shard lookup and vector mapping/effort errors. The
separate supported `_search` explanation behavior is unchanged. See the
[preflight contract](../../docs/specs/knn-explain-preflight/SPEC.md).

Vector-query preflight also visits inline radial queries in k-NN filters,
boosting, function filters and joins before query-triggered vector warming. A
top-k placement without a prepared result is refused at that boundary.
The walk does not widen execution support or change vector effort defaults.
See [the validation contract](../../docs/specs/knn-control-validation/SPEC.md).

An explicit Lucene HNSW `ef_search` above `k` widens the candidate search
while preserving the hit count or nested parent count. Search admission
reserves the wider graph's scratch space and the retained child hits from
expanded nested queries.
[Search effort contract](../../docs/specs/knn-lucene-search-effort/SPEC.md)

## Owns
The search DSL subset (`dsl/`), its translation to lucene-rust queries (`lucene_query`), the search (`search`), aggregations (`aggs/`), k-NN (`knn/`), LTR (`ltr/`), percolate, suggesters, the fetch phase (`fetch/`) and the streamed response (`response`), the overlay segment built from a shard's newest writes (`overlay/`), and the shard-kind seam (`kind`).

## Depends on
`oss-types` (settings, `DocWrite`), `oss-blob` (only the retryable no-holder error a search reports), `oss-doc` (a source as a Lucene document), `oss-ext` (analyzer plugins), `oss-rest` (its JSON tokenizer and writer), and lucene-rust, pinned in the root `Cargo.toml`. Core: never a serverless or stock crate.

## Entry points
`SearchShard<K>` is one open shard of kind `K`: its directory, its reader, its index metadata (`K::Meta: IndexInfo`) and its number. `ShardKind` names a kind's directory and metadata types.

`dsl::source::tokenizer` and `dsl::Recorder` read a body a chunk at a time; `SearchSource::parse` gives the request; `search::search` runs it over a `SearchShard`; `response::write_response` writes it as hits are fetched (the hits of every `top_hits` announced with them, one fetch round), then the aggregations; `aggs::metric::partial::reduce` reduces their shard results. Contract: [docs/specs/reader-search/SPEC.md](../../docs/specs/reader-search/SPEC.md).

LTR accepts stock XGBoost tree dumps and the existing saved-model JSON format.
See the [stock model contract](../../docs/specs/ltr-stock-xgboost/SPEC.md).

`overlay::Overlay::build` makes one in-memory segment from the writes a writer pushed above a commit's checkpoint (latest version of each id, the ids it replaces or deletes), and `overlay::estimate_bytes` bounds its heap for the pool charge ([ADR 0018](../../docs/adr/0018-tail-overlay-in-the-reader.md)). Contract: [docs/specs/reader-overlay-segment/SPEC.md](../../docs/specs/reader-overlay-segment/SPEC.md).

`overlay::find_copies` looks up the commit's live copies of the ids an overlay replaces, `overlay::candidate_ids` names them before the build, `Overlay::build_over` drops records the commit already holds and `Overlay::hidden` lists the commit documents to hide (contract: [docs/specs/reader-overlay-commit/SPEC.md](../../docs/specs/reader-overlay-commit/SPEC.md)).

`overlay::Masks` and `overlay::combine` give the searcher one segment list of the commit (hidden documents masked) and the overlay, and `Overlay::norms` its norms (contract: [docs/specs/reader-overlay-view/SPEC.md](../../docs/specs/reader-overlay-view/SPEC.md)).

`SearchShard::with_overlay` (through `Overlay::view_of`) is the shard a search sees with the overlay on top of its commit: the same shared directory, a reader over the masked commit segments and the overlay's (contract: [docs/specs/reader-overlay-search/SPEC.md](../../docs/specs/reader-overlay-search/SPEC.md)).
