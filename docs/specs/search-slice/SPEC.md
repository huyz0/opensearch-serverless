# Slice of a scroll or a point in time

## Serves

`"slice": {"id": 0, "max": 4}` (and `"field"`) in a search body, the way `SliceBuilder` reads it at OpenSearch 3.10.0: parallel readers of one scroll or one point in time (Logstash, the Spark and Hadoop connectors, reindex tools) each take one slice of the documents.

## Change

- The body's `slice` narrows the query to one share of the documents: slice `id` of `max` keeps the documents whose hash falls in `[id/max, (id+1)/max)` of the unit interval. The hash is `random_score`'s of the field, taken without the shard's salt, so every shard of an index gives a document the same value: the slices of one request set are disjoint and together complete, whatever the shard count. The query becomes a `bool` over the body's `query` with a `function_score` `min_score` bound on each side of the share. Aggregations and hits see only the slice.
- `field` is `_id` (default) or a numeric, date, float, double or half-float field with doc values. Refused as stock does (400 `illegal_argument_exception`): an unmapped field (`field x not found`), any other field (`cannot load numeric doc values on x`), `_uid`.
- The parser reads `id`, `max` and `field` as `SliceBuilder`'s object parser does: `id` below 0 (`id must be greater than or equal to 0`), `max` of 1 or less (`max must be greater than 1`), `id` not below `max` (`max must be greater than id`), an empty `field`, a missing `id` or `max`, and an unknown key (`[slice] unknown field [x]`) are refused.
- Outside a scroll or a point in time a search with a slice is 400 `search_exception` "`slice` cannot be used outside of a scroll context or PIT context". A scroll or point in time over 1,024 slices is 400 (`The number of slices [N] is too large. It must be less than [1024]...`); the limit is stock's default of `index.max_slices_per_scroll` and `index.max_slices_per_pit`, not read from the index.
- **Differs:** which slice a document lands in is this node's hash, not stock's (murmur3 of the `_id` term, `BitMixer` of a number), so slices made on two kinds of node must not be mixed; a document with no value in a numeric `field` lands in one slice, where stock keeps it in none; every shard is searched with the filter, where stock skips the shards a slice does not name; a `slice` in a multi-search or an async search is not checked for a scroll or point in time.

## Acceptance criteria

- AC-1: the slices of one request set (2, 3 and 7 of them) over `_id` each hold documents, are pairwise disjoint and together hold every document of a shard of three segments; so do the slices over a number field.
- AC-2: a slice narrows the query it is given: the slices of a range query together hold exactly its matches.
- AC-3: the parser and the field checks refuse what is listed above with stock's words.
- AC-4: the slices of a scroll over a view of two shards are disjoint, and a document is in the same slice on every shard.
- AC-5: a slice outside a scroll or a point in time is refused `search_exception`; more than 1,024 slices in a scroll are refused and freeze nothing.

## Test plan

`crates/reader/src/dsl/slice_tests.rs` (AC-1 to AC-3), `crates/node/tests/it/scroll_slice.rs` (AC-4, AC-5).

## S3 request budget

None: a slice is a filter over the segments a search reads. No request scales with documents.
