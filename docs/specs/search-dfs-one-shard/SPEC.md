# `dfs_query_then_fetch` over one shard

## Serves

The `search_type=dfs_query_then_fetch` refusal of [compatibility](../../compatibility.md). Some clients and test suites send it on every search so that scores do not depend on how documents spread over shards. Here every search that used it got a 400, even over one shard, where stock ignores it.

## Change

Ported from `TransportSearchAction.executeSearch` at OpenSearch 3.10.0. When a search reaches only one shard group, or asks only for suggestions, stock runs it as `query_then_fetch`.

- `_search` accepts `search_type=dfs_query_then_fetch`. A search of one shard answers exactly what it answers without the parameter. That holds for an index of one shard, for an index of several when `routing` or `preference` narrows the search to one, for a point in time of one shard, and for a scroll of one shard.
- A search of only suggestions is served over any number of shards, as stock serves it. Known difference: an empty `aggs` object beside the suggestions counts as no aggregations here. Stock keeps DFS for it, but with no query the scores are the same.
- A search of several shards with a query or aggregations is refused with 400 "the search type [dfs_query_then_fetch] over several shards is not supported by this node yet". This covers an index, several indexes (two of one shard each are two shards), a point in time, or a scroll. The shards are counted before pruning, as stock counts them. Stock would first gather every shard's term statistics, which is a round this node does not make. A refused point-in-time search leaves the view's deadline unmoved: the view is read without its `keep_alive`, and the deadline is moved only once the search is served.
- A scroll now reads `search_type`: an unknown type gets "No search type for [x]", as `_search` does.
- Unchanged: `_msearch` still refuses `dfs_query_then_fetch` (msearch-tuning-params), and an unknown search type still gets "No search type for [x]".

## Acceptance criteria

- AC-1: over one shard, `search_type=dfs_query_then_fetch` answers the same body as the search without it.
- AC-2: it is refused with the message above over two shards of an index, over two indexes of one shard each, over a point in time of two shards (and the view's deadline is unmoved), and over a scroll of two shards. It is also refused over two shards for a query or aggregations beside suggestions. Routed or `preference`d to one shard of two, it answers the same body as the narrowed search without it. A search of only suggestions over two shards answers the same body as it does without DFS, and a scroll of one shard is served.

## Test plan

`crates/node/tests/it/search_dfs.rs`. Each refusal site, and the parse that marks the type, was undone once, and the matching test was seen to fail.

## S3 request budget

Unchanged. A search of one shard with the parameter makes the same requests as one without it, which a test asserts. A refusal is decided from the plan the search already reads. A served point-in-time search with both DFS and `keep_alive` reads the view record twice (one more GET), so that a refusal writes nothing.

## CPU

Unchanged.

## Switch

None. A refusal becomes the answer stock gives, and a search without the parameter is unchanged.

## Risks

A client that counts on DFS's global term statistics over several shards still gets a 400. It does not get scores that silently differ from stock's.
