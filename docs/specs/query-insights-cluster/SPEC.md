# Query insights over the cluster

## Serves

The goal "measure where search time goes" on a fleet of hundreds of nodes: an operator asks one node for the slowest searches of the whole cluster, narrows them to one tenant or one caller id that spans many requests, and sees which node each one ran on and where its time went. Extends [query-insights](../query-insights/SPEC.md) (one node). Live queries and the per-peer legs of a single search are later slices.

## Change

`GET /_insights/top_queries` now answers for the cluster by default:

- The node asked reads the unrevoked leases it already holds, so finding the peers makes no store request, and sends each peer one `internal:serverless/insights/call` (a new action of this project; no Java node sends or answers it): the metric, `size`, `tenant` and `opaque_id`. A peer answers its own top records for them, the filters applied before its cut (its `size` best of the match), so the best `size` of the cluster are among the union of the peers' answers. The asked node merges them with its own, sorts by the metric, cuts to `size` and writes them. Every record keeps the `node_id` of the node that ran the search.
- Calls go out 32 at a time from a shared list, so a slow peer holds one place and not a group of 32; each peer has up to 3 seconds or what is left of the 10 seconds the whole answer has, whichever is less, and a peer not started by the deadline is a failure. The list starts at a different peer each time, so a deadline does not always cut the same nodes. Each answer is folded into the best `size` records and dropped: what the asked node holds is bounded by `size`, not by the number of nodes. A node makes at most 2 cluster-wide answers at once and answers a third with 429 `es_rejected_execution_exception` (add `local=true`). The answer carries `"_nodes":{"total":N,"successful":N,"failed":N,"failures":[{"node_id":..,"reason":..}]}`, as stock does, and a failed peer never fails the request: the answer is of the nodes that answered, so a partial answer says it is partial.
- `?local=true` answers this node alone, with no `_nodes` member; it is what a peer answers. A node never forwards a call it was sent.
- `?group_by=tenant` or `?group_by=opaque_id` answers `groups` in place of `top_queries`: the merged best `size` records (at most 1,000) grouped by the key, each group with its count of those records, the sum of the metric over them (nanoseconds, or bytes) and its worst record, worst group first. So a group summarises the cluster's slowest `size` searches, not every search of its key: ask for a larger `size` for fuller groups. A record with no key is grouped under the empty key. The keys come from records already bounded, never from a new map of unbounded keys.
- A peer that is a Java node, or runs a version without the action, answers an unknown-action error and is a failure with that reason.
- One call per node per request: the request cost is `nodes` transport calls and no store request; nothing is sent while no one asks.
- Settings, persisted and dynamic: `serverless.insights.cluster.enabled` (default on; off answers this node alone as `local=true`), `.peer_timeout_millis` (default 3,000, 100 to 30,000), `.timeout_millis` (default 10,000, 100 to 60,000).

Not in this slice: live queries, exporters, `cpu` and `memory`, grouping by shape.

## Acceptance criteria

- AC-1: the request and answer of the action round-trip on the wire, and a malformed one is refused, not read.
- AC-2: asked of one node of three, the answer holds each node's slowest search, each with its own `node_id`, ordered by the metric, cut to `size`, and `_nodes` counts three successful.
- AC-3: `tenant` and `opaque_id` narrow the answer on every node before its cut: a tenant's records of a slow peer appear when other tenants' slower records fill every node's list.
- AC-4: a peer that does not answer in time or answers an error is counted in `_nodes.failed` with its id and a reason, and the answer holds the others; one slow peer does not delay the healthy ones behind it, the whole answer ends near the deadline, and what is held is the best `size` records.
- AC-8: a third cluster-wide answer on a node at once is refused with 429; a peer's answer body past 4 MiB is refused on read.
- AC-5: `local=true` and the setting off answer this node's records and no `_nodes`; a peer never calls another.
- AC-6: `group_by=tenant` answers one group of each tenant with its count, sum and worst record, `group_by=opaque_id` likewise, `size` groups at most; any other value answers 400.
- AC-7: the answer is the same set whichever node is asked (ordering ties aside).

## Test plan

- AC-1: `crates/transport/tests/it/wire/insights.rs`.
- AC-2, AC-3, AC-5, AC-7: a writer and two search nodes over the real transport in `crates/node/tests/it/insights_cluster.rs`.
- AC-4, AC-8: unit tests in `crates/node/src/insights_peers_tests.rs` (a peer that errors, answers a status or garbage, peers past the deadline, one slow peer among 70, a deadline reached midway, only the best size held), `an_answer_body_past_the_cap_is_refused_on_read_too` (transport wire tests) and the slot in `crates/node/src/insights_cluster.rs`.
- AC-6, merge and grouping: unit tests in `crates/node/src/insights_merge.rs` and the route test above.

## S3 request budget

None: peers come from leases the node holds, and nothing is read from or written to the store.

## Switch

`serverless.insights.cluster.enabled`, default on: the cost is `nodes` calls for a request an operator makes by hand, none otherwise, and the answer is a superset of the one-node answer.

## Risks

The answer waits for the slowest peer up to `peer_timeout_millis`; a fleet of hundreds sends hundreds of small calls in chunks of 32 from the node asked, so the route is for people, not for a poll every second. A dashboard polling it should poll one node at a time and rotate. Records carry query text and ids of every tenant: the route is all-access (see [query-insights](../query-insights/SPEC.md)), and the peer action is signed with the node identity as every internal action is.
