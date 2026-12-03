# Hybrid collapse

## Serves

`collapse` on a `hybrid` search, one of the hybrid-search gaps after [hybrid-query](../hybrid-query/SPEC.md), [hybrid-sort](../hybrid-sort/SPEC.md) and the others listed there.

## Change

A `collapse` was refused with 501. As in stock 3.10.0, the sub-queries are fused as without it and the page keeps the best fused hit of each group: the first hit of each value of the collapse field in the fused order, all the documents with no value being one group. The sub-queries are not collapsed themselves, so a group's winner can be a hit that is no sub-query's best in its group. Each shard pass keeps the group key of every hit it returns (`Parts.keys`) and the coordinator drops a hit whose group an earlier hit already took, after the `min_score` cut and before the page. The total and the aggregations cover every match, not the groups. `post_filter`, `min_score`, a hybrid filter, a depth and a page compose. Each hit carries the collapse field in `fields`, as for any collapse. The fixture is recorded from stock 3.10.0 (`hybrid-collapse-one-shard`). No blob requests and no shard passes are added; the group keys are read from doc values for the hits the shard kept.

The coordinator picks each group's best fused hit over every shard (ties by shard, then hit), so a multi-shard fuse is right wherever it is reached; a `_search` over several shards is still refused as for any collapse ("[collapse] over an index of several shards is not supported by this node yet"), and only the coordinator test covers several shards, there being no stock fixture of them. Still refused (501) with a hybrid query: `collapse` with a sort and `collapse` with `inner_hits`. With `track_total_hits: false` stock does not fuse a collapsed search (it answers raw scores); this node fuses. Ties between hits of the same fused score keep document order, which stock does not promise.

## Acceptance criteria

- AC-1: a collapse keeps the first hit of each group in the fused order, with the total of every match.
- AC-2: it holds with a depth, a page, a post filter, a min score, a hybrid filter and aggregations, over a keyword and a number field, as stock does.
- AC-3: a collapse with a sort or with `inner_hits` is refused by name with 501.
