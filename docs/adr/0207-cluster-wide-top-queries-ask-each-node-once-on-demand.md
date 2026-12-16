# 0207: Cluster-wide top queries ask each node once, on demand

**Status:** Accepted after two independent reviews (2026-12-11), briefed with the diff and not the conclusion. Both required the same four fixes, all made: a sliding window of calls in place of lockstep groups, a deadline that bounds the whole answer, memory bounded by `size` and not by the nodes, and tests that would fail with the filter after the cut.

## Context

An operator with hundreds of nodes wants the slowest searches of the whole cluster, narrowed to a tenant or a caller id that spans many requests ([ADR 0206](0206-a-node-keeps-its-slowest-recent-searches-in-bounded-windows.md) keeps them per node). Pushing records to a shared place costs a request per search; a metric per tenant or id is unbounded.

## Decision

- The node asked sends each other node one signed `internal:serverless/insights/call` (this project's own; no Java node answers it), found in the leases it already holds, and merges. Nothing is sent while no one asks, and no store request is made.
- Each peer applies the filters before its own cut, so the cluster's best `size` are among the union of the peers' best `size`; the asked node folds each answer into a running best `size` and drops it.
- 32 calls at a time from one list that starts at a different node each time; each call has `min(peer_timeout, time left)`; a node not started by the deadline is a failure in `_nodes.failed`. A node makes at most two such answers at once and answers a third with 429.
- A peer's answer is capped at 4 MiB on read as on write. A node never forwards a call it is sent.

## Refused

- Streaming every node's records to one place on a timer: requests and bytes with no one looking.
- A fixed order of nodes: a deadline would always cut the same nodes.
- Grouping over every record of the cluster: it needs a count per key from each node on the wire; groups summarise the best `size` records instead and say so.

## Consequences

- A request costs one small call to each node and holds one HTTP worker for up to the deadline (10 s by default): it is for people, and the 429 keeps a script from fanning out many at once.
- The route serves query text of every tenant from every node to an all-access caller; it was all-access already for one node.
- A peer that is a Java node or an older build answers an unknown-action error and is a failure with that reason.
