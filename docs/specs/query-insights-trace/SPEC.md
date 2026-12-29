# Trace id in query insights

## Serves

The goal "measure where search time goes" joined to tracing: from a slow search found in top queries or live queries, an operator takes its trace id to `GET /_trace/{id}` for the spans, and from a trace id finds the search on any node. Extends [query-insights](../query-insights/SPEC.md), [query-insights-cluster](../query-insights-cluster/SPEC.md) and [query-insights-live](../query-insights-live/SPEC.md).

## Change

- Each top query record and each live entry carries `x_serverless.trace_id`: the 32 hex digits of the request's trace id from the request context, empty only for work outside a request (a request without a `traceparent` is given a generated id).
- `GET /_insights/top_queries` and `GET /_insights/live_queries` take `trace_id=<32 hex>`: only records of that trace, applied on each node before its cut, as `tenant` and `opaque_id` are. A trace id is a filter only: it is never a key of any state, and not a group_by value.
- The internal insights call carries the filter as a trailing string of the request, read only when the request has more bytes (so a request of an earlier build is read with no trace). A node of an earlier build ignores the trailing string and answers unfiltered, so the asked node drops from the peers' records every one that is not of the trace asked for; a mixed-build cluster answers correctly, with the old nodes' own matching records only.
- Spans: `GET /_trace/{trace_id}` on the node named by `node_id` serves that node's spans of the trace.

## Acceptance criteria

- AC-1: a search sent with a `traceparent` header is listed by `top_queries?trace_id=<its id>` asked of another node, with that id in `x_serverless.trace_id` and its own `node_id`; a search of another trace is not listed.
- AC-2: a live entry carries `x_serverless.trace_id`, and `live_queries?trace_id=` lists only the entries of that trace.
- AC-4: records a peer returns that are not of the trace asked for are dropped by the node asked; `trace_id` of another case is read and one that is not 32 hex digits is 400.
- AC-3: the wire request round-trips with the trace id, is read without it when the bytes end after `opaque_id` (an earlier build's request), and every other cut is refused.

- AC-5: the tenant a search's index belongs to is set on the request context when the search is read, so its logs, spans and calls to other nodes (the tenant header) carry the same tenant that insights records name; no request, no change.

## Test plan

- AC-1: `a_search_is_found_across_the_cluster_by_its_trace_id` (`crates/node/tests/it/insights_cluster.rs`).
- AC-2: `a_trace_id_filters_the_live_list_and_is_written_on_the_entry` (`crates/node/src/insights_live_tests.rs`).
- AC-5: `a_tenant_set_mid_request_is_carried_and_none_is_set_outside_one` (`crates/obs/src/context.rs`).
- AC-4: `records_of_other_traces_are_dropped_whatever_the_peer_sent` (`crates/node/src/insights_merge.rs`) and the cluster test above.
- AC-3: `a_request_round_trips_and_refuses_every_cut` (`crates/transport/tests/it/wire/insights.rs`).

## S3 request budget

None.

## Switch

None: a string copied into a record already being kept, and one filter comparison.

## Risks

None beyond the above: the answer's size cut may be taken on a peer before records are dropped here, so a mixed-build cluster can answer fewer than `size` records.
