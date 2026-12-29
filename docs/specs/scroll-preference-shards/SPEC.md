# A scroll's `preference=_shards:<ids>`

## Serves

Stock compatibility for a scroll started with `preference=_shards:<ids>`, the way opensearch-hadoop and Trino read one partition: each plans one partition per shard from `_search_shards` and scrolls it with `preference=_shards:<n>|_local`. `_search`, `_count` and `_msearch` honour the preference ([search-preference-shards](../search-preference-shards/SPEC.md)), but a scroll refused it, so those connectors could not read here at all.

## Change

- `/{index}/_search?scroll=` takes a `preference` URL parameter. One of `_shards:<ids>[|...]` freezes only the named shards that the index has, and the scroll counts and pages those alone. Any other preference has no effect, as on `_search`. The ids are parsed as `_search` parses them: an id that is not an `int` answers 400 `number_format_exception`.
- A preference that names none of the index's shards answers 400 `illegal_argument_exception`, and no view is left pinned. **Differs:** stock answers an empty first page with `_shards.total` 0; a scroll here pages over a view, and a view of no shard has nothing to answer from.
- The view of a scroll pins only the shards it names, so N connector partitions over N shards freeze each shard once, not N times.
- A point-in-time create still refuses `_shards:` with 501.

## Acceptance criteria

- AC-1: on a three-shard index, a scroll with each `_shards:<n>|_local` alone, followed to its empty page, answers each document of that shard; the three scrolls together hold every document exactly once, and each first page's total is that shard's `_count` with the same preference.
- AC-2: a scroll with `_shards:9` on that index answers 400 and leaves no view live; `_shards:x` answers 400 `number_format_exception`.
- AC-3: a scroll with `preference=_local` reads every document.
- AC-4: a capture narrowed to shard 1 of a three-shard index whose shards 0 and 2 have published nothing succeeds with one frozen shard, at a capture's constant and 1 GET; one naming no shard of the index sends only the descriptor's GET.

## Test plan

`crates/node/tests/it/search_preference.rs` (AC-1 to AC-3); `crates/meta/tests/it/descriptors/point_in_time_capture.rs` (AC-4).

## S3 request budget

A capture costs a constant (the descriptor's 2 GETs, the marker's 1 HEAD and 2 PUTs, the finish's 1 GET and 1 PUT) and 1 GET a frozen shard. Narrowed, it reads one GET a named shard instead of one a shard of the index: a connector's N scrolls over N shards cost N captures of 1 shard each rather than N of N, so the shard reads fall from N² to N. Pages are unchanged. A preference naming no shard costs the descriptor's 1 GET and writes nothing.

## CPU and memory

One parse of the preference, bounded by its length, and a filter of the index's shard ids before any read.

## Risks

- A scroll id written by this change carries a view of fewer shards; an older node reading it pages the view's shards as it always has, so ids stay readable both ways.
