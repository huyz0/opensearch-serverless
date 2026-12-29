# `_cat/thread_pool` and `_cat/recovery`

## Serves

Stock compatibility for two cat tables that operators and monitoring scripts read: `_cat/thread_pool` (rejections and queues, a common alert source) and `_cat/recovery` (whether shard copies are moving). Both answered 400 "no handler found". Neither has anything to measure here: a node runs no Java thread pools, and no shard copy is ever recovered, since any node reads any shard from the store. Each answers stock's columns with what is true: zero counts, and no recoveries.

## Change

- `GET /_cat/thread_pool` and `/_cat/thread_pool/{thread_pool_patterns}` draw `RestThreadPoolAction`'s columns (default `node_name name active queue rejected`, every other column through `h`, with stock's aliases) for the pools stock's `ThreadPool` registers on every node, each with its type from `THREAD_POOL_TYPES` (`search`, `search_throttled`, `index_searcher` and `stream_search` are `resizable`), zero counts, `queue_size` and `total_wait_time` stock's unset `-1`, and the size columns empty. The rows are the answering node's alone, as `_nodes/stats` answers ([node-stats](../node-stats/SPEC.md)). The patterns are comma-separated names, each a name or one `*` wildcard.
- `GET /_cat/recovery` and `/_cat/recovery/{index}` draw `RestCatRecoveryAction`'s columns (with `translog_ops` and `translog_ops_recovered` among the defaults) and aliases, with no rows. **Differs:** a name that is no index answers an empty table too, rather than 404: checking it would cost a store read for a table that is always empty.
- With security on, `_cat/thread_pool` is `cluster:monitor/nodes/info`, as the nodes routes are; `_cat/recovery` has no row and needs `all_access`.

No switch: the old behaviour was a refusal, and neither route makes a store request.

## Acceptance criteria

- AC-1: `GET /_cat/thread_pool?v` answers the default header and a row for each standard pool, every row the answering node's, with no store request.
- AC-2: `/_cat/thread_pool/search,wri*` with `h=name,type,size,queue_size&format=json` answers the `search` and `write` rows in that order, `search` of type `resizable` and `write` of type `fixed`; `twt` names `total_wait_time`, `-1`; a pattern matching no pool answers an empty table.
- AC-3: `GET /_cat/recovery?v` answers stock's full default header, from `index shard time type` to `translog_ops translog_ops_recovered translog_ops_percent`, and no rows; `h=i,s,to,tor,top` draws those columns by alias; `/_cat/recovery/logs?format=json` answers `[]`; neither makes a store request.
- AC-4: with security on, both thread pool paths need `cluster:monitor/nodes/info`.

## Test plan

`crates/node/tests/it/nodes_routes.rs` (AC-1 to AC-3) over a real server socket and the emulator; the pattern matcher's unit test in `crates/node/src/cat_node_route.rs`; AC-4 in `crates/node/src/security_authz/tests.rs`.

## S3 request budget

None. The thread pool table reads the membership the node already refreshes, for its own name and address.

## CPU and memory

A table of fifteen rows, or of none.

## Risks

- An alert on thread pool rejections never fires here. Search admission's own refusals are counted at `GET /_prometheus/metrics`.
