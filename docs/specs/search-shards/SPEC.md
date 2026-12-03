# `_search_shards`

## Serves

Stock compatibility for `GET|POST [/{index}]/_search_shards` (`client.search_shards`; `RestClusterSearchShardsAction` and `ClusterSearchShardsResponse` at OpenSearch 3.10.0), which answered 404. Data connectors (opensearch-hadoop, Trino) read it to plan one partition per shard, then read each with `preference=_shards:<n>`, which narrows a search since the change before this one.

Two design reviews disagreed on which node a shard reports, and a tie-break review chose no node, 2 to 1:
- No node holds a shard: any node reads any shard from the store, and `_cluster/state` and `_cat/shards` already draw every shard on no node.
- Stock itself answers `node: null` for an unassigned copy, and both connectors cope: opensearch-hadoop gives such a partition no preferred location, and Trino picks a node from `_nodes/http`. Behind a load balancer (`es.nodes.wan.only`), node addresses are not used at all.
- Naming the answering node would send every partition of a job to one address, and naming a member per shard would claim a placement that does not exist.

## Change

- The answer is `{"nodes":{},"indices":{"<index>":{},...},"shards":[[{shard}],...]}`. Each shard is one group of one copy: `state` STARTED, `primary` true, `node` and `relocating_node` null, `shard` and `index`, sorted by shard id, then index name, as stock's `ShardId.compareTo` sorts its shard iterators. `allocation_id` is left out, as `_cluster/state` leaves it.
- The shards are the ones a search of the indices visits: each live shard (a shard mode's live units), or those the `routing` values route to on an index of several (a routing partition lists every shard, as a search of it visits every one). A unit layout that does not parse answers 500, never a short list. A `preference` of `_shards:<ids>` keeps only the ids it names, as a search does; another preference has no effect.
- The indices are names, patterns or aliases, read from their descriptors as `_cat/indices` reads them, `_all` or none meaning every index. A name that does not exist is skipped unless `ignore_unavailable=false`, which answers 404, as stock's lenient default does. Each index is `{}`. Stock writes `"aliases"` for an index reached through an alias; here the alias is not carried through the listing, and an alias filter does not exist.
- `local`, `allow_no_indices` and `expand_wildcards` are accepted with no effect; any other parameter is 400. A `_shards:` id that is not an `int` is 400 `number_format_exception`.
- Past 5,000 shards the request is refused (400 `too_many_shards`), never answered short: a connector given a short list would skip shards silently.
- `/{index}/_search_shards` is authorised as `indices:admin/shards/search_shards` on its indices, an action of its own that stock's `read` action group does not hold either; `/_search_shards` as `all_access`. A role with document-level security is refused both, as every route that cannot carry its filter is.

## Acceptance criteria

- AC-1: over a three-, a one- and a two-shard index, the answer lists the six shards sorted by shard id then index name, each STARTED, primary, on no node, with `nodes` `{}` and each index `{}`; POST answers as GET, and a pattern or no index names the same shards.
- AC-2: `preference=_shards:2,0|_local` lists shards 0 and 2; `preference=_local` lists all three; `routing=r` lists the one shard a search routed by `r` visits; on an index with a routing partition and one with `number_of_routing_shards`, the listing holds as many shards as a search routed by `r` visits.
- AC-3: a missing name is skipped, and with `ignore_unavailable=false` answers 404; a bad `_shards:` id and an unknown parameter are 400.
- AC-4: listing two concrete indices sends exactly 2 GETs and no LIST.
- AC-5: a role holding `read` alone is refused; one granted `indices:admin/shards/search_shards` on `docs*` lists `docs` and is refused `other`; a role with document-level security is refused.

## Test plan

`crates/node/tests/search_shards.rs` (AC-1 to AC-4), `crates/node/tests/server/boot_security_dls.rs` (AC-5).

## S3 request budget

One descriptor GET per index, one LIST per pattern and one GET per alias, under the existing cap on matches, as `_cat/indices`. No shard is opened and nothing is read while no one asks.

## CPU and memory

O(shards) to list and write them; 384 bytes reserved for each shard before it is listed, and at most 5,000 shards.

## Risks

- A connector that needs a node per shard and is not behind a load balancer gets none, as it would for an unassigned shard in stock.
- Connectors read a partition through a scroll, which still refuses `preference`; until it accepts one they fail loudly with 400 rather than reading duplicates.
