# Core search extraction: the search code over a shard of any kind

## Serves

ADR 0218 section 8 and milestone M4 (a Rust data node holds stock index shards): the DSL, mappings, aggregations, fetch and response rendering in `oss-reader` move into a `core` crate behind a shard-files seam, so a stock shard engine searches its local Lucene shard with the same code, and `oss-reader` keeps the bucket-backed half. Decisions and the two reviews: `/mnt/project-files/stock-mode/s3-core-search-options.md` (project files), summarised here.

## Change

Staged, each stage its own PR with no serverless behaviour change:

1. **Shard-kind seam, inside `oss-reader`.** `kind::ShardKind` names a kind of shard: the directory its files are read through (`Directory`) and its index's metadata (`Meta: IndexInfo`), plus whether the directory stages disk HNSW graphs. `kind::SearchShard<K>` is the open shard (same fields as before: `directory`, `reader`, `meta`, `shard`). `IndexInfo` reads the index's uuid, mapping, analysis and settings (as `oss_types::settings::Source`, where a list reads as unset). The search code is generic over `S: ShardKind` instead of `S: BlobStore`; `oss-reader`'s `Bucket<S>` is the bucket-backed kind and `OpenShard<S>` is `SearchShard<Bucket<S>>`, so callers compile unchanged and each kind's search compiles to the code it had. The query-cache opt-out and `index.max_result_window` read through `IndexInfo`; `knn::index_effort` takes any `Source`.
2. **Overlay records, metadata, errors and tests.** The in-memory segment percolate builds is generic over a `DocWrite` record trait in `oss-types` (`WalRecord` implements it); the mapping-and-pins half of reading index metadata is shared; the moved code returns `MappingError`; unit tests open shards of an in-memory kind.
3. **The move.** The code moves to `crates/search` (`oss-search`, family `core`, layer 3, beside `oss-shard-engine`); `oss-reader` re-exports it at the old paths and keeps the bucket-backed open, prefetch, frozen, commit-push and pruning code, the overlay sources over write-log records, and the tests that count requests against the bucket.

## Acceptance criteria

- AC-1: a search over a shard of another kind (files in memory, metadata in a map) answers exactly as the same shard read from the bucket: hits, scores, sort values, totals and aggregation partials. Test: `a_search_over_another_kind_of_shard_answers_as_the_bucket_shard_does`.
- AC-2: a shard of another kind reads its index settings through the seam (`index.max_result_window`, trimmed, with the node's ceiling as the fallback). Test: `a_shard_of_another_kind_reads_its_settings_through_the_seam`.
- AC-3: no serverless request count, budget or golden response changes: `oss-reader`'s and `oss-node`'s tests, the request-budget check and the no-stock run pass unchanged with each stage. Gate: `scripts/gate.sh`.
- AC-4: `oss-search` depends on no serverless or stock crate, tests included. Gate: `scripts/check-layering.py` (family `core`).

## S3 request budget

Unchanged: the same code runs over the same directory; no request is added or removed.

## Switch

None: a refactor with no behaviour change.

## Risks

- A long-lived branch touching `crates/reader` conflicts with the move in stage 3; that stage moves files whole and edits only the few that change crate (seven test files and the overlay module), so git's rename detection carries other branches over.
