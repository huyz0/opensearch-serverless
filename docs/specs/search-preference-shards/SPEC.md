# `preference=_shards:<ids>`

## Serves

Stock compatibility for a search's `preference` of `_shards:<ids>` (`OperationRouting.preferenceActiveShardIterator` at OpenSearch 3.10.0): only the named shards are searched. Connectors that split a read by shard (opensearch-hadoop, Trino) plan one partition per shard from `_search_shards` and read each with `preference=_shards:<n>`. While the preference had no effect, each partition read the whole index and every document came back once per shard, so this ships before `_search_shards`. Those connectors read through a scroll, which refused `preference` until [scroll-preference-shards](../scroll-preference-shards/SPEC.md) served it. Two design reviews and a tie-break review found it a prerequisite.

## Change

- `_search`, `_count` and an `_msearch` item's header `preference` of `_shards:<ids>[|...]` narrow the shards the search visits, after `routing` narrows them: the ids the index has, each once. An index of one shard named by `_shards:1` is searched on no shard and answers no hits. A shard mode's ids are its live units.
- What follows `|` (`_local`, `_prefer_nodes:` and the rest) chooses nothing: every shard has one copy, which any node serves. Any other preference still has no effect.
- An id that is not an `int` answers 400 `number_format_exception` (`For input string: "<id>"`), as `Integer.parseInt` answers it; an empty piece between commas is one. Stock parses the ids shard by shard and stops at the first match, so `_shards:0,x` succeeds there on shard 0; here every id is parsed and it is refused. Trailing commas are dropped, as Java's `String.split` drops them. An id the index lacks matches no shard.
- A scroll still refuses `preference`. A point-in-time create refuses `_shards:` with 501, as it refuses `routing`, and an asynchronous search refuses it with 400: both would search every shard. Their other preferences keep no effect.

## Acceptance criteria

- AC-1: on a three-shard index, `_search` with each `_shards:<n>` alone answers `_shards.total` 1, and the three answers hold every document exactly once; `_count` with each sums to the index's count.
- AC-2: `_shards:0,2,9` on that index answers `_shards.total` 2; `preference=_local` searches every shard.
- AC-3: on a one-shard index `_shards:0` answers every document and `_shards:1` none, with `_shards.total` 0.
- AC-4: an `_msearch` item whose header names `_shards:1` answers part of the index, and an item without one all of it.
- AC-5: `_shards:x` answers 400 `number_format_exception`, on `_search` and in an `_msearch` header.
- AC-6: `routing` and `_shards:` together visit the shards both keep; `_search` and `_count` over two indexes are narrowed on each; `_count` and an `_msearch` item narrowed to no shard answer nothing.
- AC-7: a point-in-time create with `_shards:` answers 501 and an asynchronous search with it 400.

## Test plan

`crates/node/tests/it/search_preference.rs` (AC-1 to AC-7); unit tests in `crates/node/src/search_route.rs` (parsing and narrowing).

## S3 request budget

None added: the planned shards are filtered after the plan's descriptor reads, so a preference visits fewer shards, never more.

## CPU and memory

One parse of the preference, bounded by its length, and one filter of the planned shards.

## Risks

- A reader-only node searches an index's one shard whatever the preference names; only a coordinator plans shards.
