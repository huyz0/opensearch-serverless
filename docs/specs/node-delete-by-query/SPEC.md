# Delete by query over a writer node's shards

## Serves

R10.7 (delete-by-query), node side. Uses the coordinator's walk ([coordinator-by-query](../coordinator-by-query/SPEC.md)); the reader half is [by-query-search](../by-query-search/SPEC.md).

## Change

- `oss-node`: `by_query` with `POST /{index}/_delete_by_query`: `ByQueryService` parses the request, walks the index's shards (shard count from the routes) with `walk`, and deletes each hit through the `_bulk` machinery conditional on the hit's `_seq_no` and `_primary_term` (`DeleteChange`). The search is `ShardMatches`, a trait the node's reader implements.
- Parameters: `conflicts` (`abort`, `proceed`), `max_docs`, `refresh`, `scroll_size`, `timeout`. Refused 400: `slices` other than 1, `requests_per_second` other than -1.
- Not changed: update-by-query, `_routing` on hits (a custom-routed document is not found by its default shard), the reader.

## Acceptance criteria

- AC-1: the matching documents are deleted and the answer counts `total`, `deleted`, `batches`, `version_conflicts`, `noops`; documents not matched stay.
- AC-2: the `query` object is handed to the search as JSON text.
- AC-3: a document rewritten after the search is a version conflict: with the default `conflicts=abort` the answer is 409 with the conflicting id in `failures`; with `conflicts=proceed` it is 200, counted, and the walk goes on.
- AC-4: `max_docs` bounds the documents deleted.
- AC-5: a missing index is 404, a body without `query` or that is not JSON is 400, and the unsupported parameters above are 400.

## Test plan

`crates/node/tests/server/by_query_route.rs`: a real writer role and server, the search faked with the hits a test records from its own index responses. Seen failing with the conditional dropped from the delete.

## S3 request budget

Unchanged by this piece: the deletes are `_bulk` writes into the node log, one page of at most 1,000 at a time (admitted to a write budget), and the searches are the reader's.

## Switch

None: a new route; it deletes only what the caller's query selects.

## Risks

- One bulk run per hit: correct and simple, not the fastest. A page could be one group (`apply_group`); left for measurement.

## URL search parameters

- AC-6: `q` with `df`, `analyzer`, `analyze_wildcard`, `lenient` and `default_operator` is one `query_string` query (as `RestActions.urlParamsToQueryBuilder` builds it) that replaces the body's `query`, and a request with `q` needs no body; without `q` a missing body or query is still 400. The same on `_update_by_query`, whose `script` is still required (so it still needs a body).
- AC-7: `size` is `max_docs` (two different values are 400); `scroll`, `request_cache`, `ignore_unavailable`, `allow_no_indices`, `ignore_throttled`, `stats` and `search_timeout` are accepted and change nothing; `search_type` other than `query_then_fetch` and `dfs_query_then_fetch` is 400 `No search type for [x]`, and `expand_wildcards` other than `open` is 400. `preference`, `sort`, `version` and `pipeline` stay refused as unknown parameters. A reindex takes none of these.
- AC-8: `routing` (comma-separated values) on a delete or update by query narrows the shards the search visits to those the values route to, as a search's `routing` does (`OperationRouting.searchShards`): no value, or an index with a routing partition, visits every shard. A reindex's `routing` stays refused (it names the destination routing in stock).
