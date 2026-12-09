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

## Amendment (2026-12-09): term filters of low-cardinality fields

The commit manifest also carries `field_blooms` ([spec](../specs/prune-term-bloom/SPEC.md)): a Bloom filter of the distinct terms of each keyword or text field that has at most `serverless.search.prune.bloom_max_terms` of them in the commit (default 256, 0 writes none). A term between a keyword's min and max opens every shard on bounds alone; the filter rules the shard out when the commit has no such term, which prunes a status, region or tenant id that bounds cannot.

- **Format:** a new top-level key with its own hash tag (`fnv1`, a crate-local hash, not Lucene's `FuzzySet`, because `oss-format` has no Lucene dependency and a pinned golden test holds the bytes); a manifest under another tag, a malformed entry or a field over the budget reads as no filter (a "maybe"). The Java reader skips the key; a Java republish drops it. A union of commits drops the filters.
- **Cost:** no request. The register grows by at most 2 KiB more (about 700 bytes for a field at the 256-term default, 1.4 KB at the 512 maximum, so two or three such fields; more when fields are small), 4 KiB with the bounds. Publish reads each field's term count from metadata first and enumerates only fields under the cap.
- **Judge:** a lowered `Term` or `TermInSet` on a `MUST` or `FILTER` path is excluded when its bytes are not in the field's filter. The lowered bytes are already analysed as the index analysed them, so no analyzer rule is needed. `should`, `must_not`, prefix, wildcard, regexp, fuzzy and phrase stay "maybe"; a `should` list that is wholly required through `minimum_should_match` is not judged yet.
- **Safety:** a false positive keeps the shard, a lost term would hide hits, so the filter is rebuilt from the commit's own segments at every publish and only widens (a deleted document's term stays until a merge). A brand-new term inside the keep window is skipped by a filter as a new keyword outside the bounds is, within `keep_millis`.
- **Setting:** dynamic: the cluster settings follower sets the cap the next publish reads; the value at node start comes from the register as for the other writer knobs.
