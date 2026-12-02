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
- The Java's prefix-group rollups are not ported: the Rust node refuses wildcard patterns and caps a search at 64 indexes.

## Alternatives rejected

- Judging the DSL with a second parser of ranges and dates, as the Java does: two parsers drift; lowering once with the shard's own code makes exclusive bounds, date math, time zones and coercion exactly the query's.
- Judging warm shards: their BKD root test is already in memory, so it saves nothing.
- A cached head verdict (the reader's 2 s unowned cache): a shard taken and written inside the window would be pruned with its refreshed write; the term check makes an uncached read in manifest-then-head order safe.
- Pruning on by default: under the default config writers never give heads back, so excluded shards stay owned, prune nothing, and cost one head GET each.

## Consequences

- Every Rust-published manifest carries a digest Java coordinators can prune on, so it is written in the Java's exact form (`format` from the mapping, `locale` `und`).
- With the switch on, a pruned cold shard costs descriptor (shared), register and head instead of an open; an excluded but owned one costs one GET more.
- What would flip the default: shards that are quiet being unowned (give-back on), or asking the holder over transport whether it holds writes past the commit, which costs no S3 request.
