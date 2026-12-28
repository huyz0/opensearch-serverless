# oss-reader

The search role. Serves queries from immutable published segment blobs plus the tail records a writer pushed to it. Never writes to the object store.

## Owns
Opening published commits, the page cache over ranged segment reads, and the overlay sources built from the writer's pushed records: the bucket half of a shard. A shard it opens is an `OpenShard<S>`, a `SearchShard` of the `Bucket<S>` kind; the search itself (DSL, aggregations, fetch, response) is [`oss-search`](../search/README.md), re-exported here at the paths it had.

## Depends on
`oss-types`, `oss-blob`, `oss-format`, `oss-cluster`, `oss-doc`, `oss-ext`, `oss-search`, and lucene-rust (`lucene-store`, `lucene-index`, `lucene-search`, `lucene-analysis`, `lucene-util`, pinned in the root `Cargo.toml`). Never `oss-writer` (siblings stay independent).

## Entry points
`open_shard(store, cache, base, index, shard)` opens a shard's latest published commit, or in two steps `ShardFiles::open_with_meta` then `open_located`, with `open_cost::open_bytes` between them estimating what the open keeps in the heap ([ADR 0014](../../docs/adr/0014-open-indexes-pool.md)); `ShardFiles::open` finds its files with two GETs; `EngineStore` is lucene-rust's `BlobStore` over a commit. Contract: [docs/specs/reader-open-commit/SPEC.md](../../docs/specs/reader-open-commit/SPEC.md).

`open_frozen_shard(store, cache, base, index, view, shard)` opens the commit a point in time froze of a shard (`ShardFiles::open_frozen`: one GET, the commit register never read). Contract: [docs/specs/reader-frozen-view/SPEC.md](../../docs/specs/reader-frozen-view/SPEC.md).

`overlay::Ready` (a finished overlay with the commit's copies of its ids) and the `overlay::OverlaySource` trait are what a search asks for the overlay of the shard it serves: finished, or nothing (contract: [docs/specs/reader-overlay-source/SPEC.md](../../docs/specs/reader-overlay-source/SPEC.md)).

`overlay::local_checkpoint` reads the local checkpoint a commit holds from its user data, and `IndexMeta::mapping_json` keeps the mapping's JSON source for the overlay builder (contract: [docs/specs/reader-overlay-checkpoint/SPEC.md](../../docs/specs/reader-overlay-checkpoint/SPEC.md)).
