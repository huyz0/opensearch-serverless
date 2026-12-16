# 0109: a search skips the cold shards a pruning digest rules out, and caps the cold shards it opens

**Status:** Accepted after two independent reviews, 2026-12-02

## Context

A search over an alias of daily indexes, or a many-shard index, with a range filter opens every shard it names. On a node that has not served them each is a cold open: descriptor, commit register, the segments' opening reads, the query's reads, and an `open_indexes` charge that can evict shards other searches use. The Java shell writes a per-commit pruning digest into the manifest (`store/PruningDigest.java`), skips shards whose digest rules the query out (`ops/SearchFanout.prune`), and refuses a search activating more than `serverless.search.max_activations_per_query` (1,024) cold shards. The Rust node has neither, and plans a search by opening shard 0 of every index.

## Decision

[search-shard-pruning](../specs/search-shard-pruning/SPEC.md):

- The Rust writer computes the digest of the commit it publishes from the committed segments' BKD root bounds and writes it in the Java's manifest JSON, always, with no switch: no request, a few hundred bytes in a register already read.
- A search plans from the index descriptor (one GET an index) instead of opening shard 0, and a cold shard opens from the descriptor and register bytes the plan read. Not switched: it wins everywhere.
- With `serverless.search.prune.enabled`, a cold shard whose register digest excludes the query, judged on the query as the shard's own `to_lucene` lowers it, and whose head (read uncached) names no owner or writer at the manifest's term and the index's uuid, is skipped and reported in `_shards.skipped`. Off by default.
- `serverless.search.max_cold_shards_per_query` (default 1,024) refuses a search with more cold shards after pruning, or with `allow_partial_activation=true` answers from those within it.
- **Amended 2026-12-02 (two more independent reviews):** what pruning reads is kept between searches (`serverless.search.prune.keep_millis`, default 2 s, 0 to 60 s). A skipped shard's term and digest are kept, and *verified* once a register read that started after a quiet head read finished is still at that term. A verified digest skips its shard with no request while its quiet head sight is younger than the keep, and with one head read after it. A kept descriptor judges but never opens; a shard that is opened reads it again. This accepts, within the keep, the staleness the first bullet under "Alternatives rejected" refused: a shard taken and written inside the keep can be skipped with that write. The keep matches the reader's own 2 s released-head verdict, so a skip is no staler than a search of an open shard, and 0 turns it off for heads and descriptors.
- The Java's prefix-group rollups are not ported: the Rust node refuses wildcard patterns and caps a search at 64 indexes.

## Alternatives rejected

- Judging the DSL with a second parser of ranges and dates, as the Java does: two parsers drift; lowering once with the shard's own code makes exclusive bounds, date math, time zones and coercion exactly the query's.
- Judging warm shards: their BKD root test is already in memory, so it saves nothing.
- A cached head verdict (the reader's 2 s unowned cache): a shard taken and written inside the window would be pruned with its refreshed write; the term check makes an uncached read in manifest-then-head order safe. (Since amended: a quiet sight is kept for `keep_millis`, see Decision.)
- Pruning on by default: under the default config writers never give heads back, so excluded shards stay owned, prune nothing, and cost one head GET each.

## Consequences

- Every Rust-published manifest carries a digest Java coordinators can prune on, so it is written in the Java's exact form (`format` from the mapping, `locale` `und`).
- With the switch on, a pruned cold shard costs descriptor (shared), register and head instead of an open; an excluded but owned one costs one GET more.
- What would flip the default: shards that are quiet being unowned (give-back on), or asking the holder over transport whether it holds writes past the commit, which costs no S3 request.

## Amendment (2026-12-08): keyword bounds and absent fields

The digest judged only one-dimensional numeric and date point ranges. The commit manifest now also carries `field_bounds` ([spec](../specs/prune-field-bounds/SPEC.md)): each keyword field's smallest and largest term (at most 32 bytes, UTF-8), and the mapped fields no segment holds (at most 64 names, 2 KiB in all). The judge excludes a shard on a term, terms, prefix or keyword range outside a bound, and on a term, prefix, range or `exists` query over an absent field, on `MUST` and `FILTER` paths only.

- **Format:** a new top-level key. The Java `CommitManifest.parse` skips unknown keys (`default -> skipChildren`), so Java readers are unaffected; a Java republish drops it, which only stops pruning on it. The numeric `digest` is untouched.
- **Cost:** no request. The register grows by up to 2 KiB (1,222 bytes for 20 keyword fields of 12-byte names and values, measured). Written always, as the numeric digest is; judging stays behind `serverless.search.prune.enabled`.
- **Decision process:** two independent subagent reviews of the spec, briefed with the code and not the conclusion, both approved with changes (a keyword range lowers to `MultiTerm`, `exists` has two lowered forms, the prefix rule, no separate setting); all applied.
- **Not here:** geo and text bounds. Text terms are analysed and a min and max say little; geo needs the two-dimensional BKD root bounds, a later slice.

## Amendment (2026-12-09): geo_point boxes

`field_bounds` also carries each `geo_point` field's box: the smallest and largest encoded latitude and longitude over every segment's BKD root bounds ([spec](../specs/prune-geo-bounds/SPEC.md)). A `geo_bounding_box` (a two-dimension point range, or two across the dateline) and a `geo_distance` (the engine's own filter box, `Rectangle::from_point_distance` encoded as its weight encodes it, in two longitude ranges) are excluded when they miss the box; polygon, shape, sorts and aggregations are not judged.

- **Format:** a `geo` member of `field_bounds`, `"name":[lat_min,lat_max,lon_min,lon_max]`; the Java skips the whole key. At most 8 fields and 1,024 bytes, apart from the 2 KiB keyword and absent budget, which does not change.
- **Cost:** no request. 512 bytes in the manifest for 8 fields of 12-byte names (measured); the boxes are read from segment metadata the open already parsed.
- **Decision process:** two independent reviews of the spec, briefed with the code, both said proceed with changes (spoil the field across segments, the dateline longitude ranges of a distance, dereference before the downcast, a separate byte budget, a compact wire form); all applied.
