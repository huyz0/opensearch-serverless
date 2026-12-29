# Peer legs of a search in the profile

## Serves

The goal "measure where search time goes" when the time is spent waiting on another node: a profiled search names each node it called, how many calls and how long, and which was slowest. Extends [search-profile](../search-profile/SPEC.md), whose Risks said per-node legs were a later slice.

## Change

A search runs wholly on the node that received it; the call it makes to another node is the ask to a shard's writer for its tail (a reader that holds no grant asks on the search's own thread and waits). The overlay builder's background fetches serve many searches and are not attributed to one; the freshness check that a writer answers for a Java coordinator, and the forward call, are not timed in this slice. A call inside a scope shared by several requests (a split scope) is not added to any. Each such call is timed on the calling node and added to the request's own tally under the name of the node called. `profile.serverless` gains:

```
"nodes": [ { "node_id": "w", "calls": N, "time_in_nanos": N } ],
"slowest_node": "w"
```

`nodes` lists the nodes this search called, slowest first, at most 8; calls to more than 8 distinct nodes are added to one entry named `others` (a real node of that name merges into it); `slowest_node` names the slowest named node, never `others`. It is an empty array, and `slowest_node` is absent, for a search that called no node (the usual case: a held shard under a grant). The time is the wall time of each call as the caller saw it, so it includes the network and the peer's own work and cannot be split between them; calls made on parallel threads add up and can exceed the search's wall time.

Not in this slice: the peer's own breakdown carried back on its reply (the tail action's reply is a fixed wire shape shared with the Java shell), and a Java peer's time beyond the round trip.

## Acceptance criteria

- AC-1: a call to a node made while a request's tally is entered is added to that node's entry (calls and nanoseconds); a thread with no tally adds nothing.
- AC-2: the entries are kept to 8 names plus `others`, the sum of calls and time is the same with or without the cut, and a request's own memory for it stays bounded however many nodes it calls.
- AC-3: a profiled search whose reader asked a writer for its tail lists that writer in `nodes` with at least one call and names it in `slowest_node`; one that asked none has `nodes: []` and no `slowest_node`.
- AC-4: a search without `profile: true` is unchanged.

## Test plan

- AC-1, AC-2: unit tests in `crates/blob/src/cost_peers.rs`.
- AC-3: `the_ask_to_a_writer_is_a_leg_of_the_search_that_waits_on_it` in `crates/node/src/tail_fresh_observed_tests.rs` (a fake writer, no grant, a tally entered), and the shape check `a_profiled_search_that_asked_a_writer_names_it` in `crates/node/tests/it/insights_cluster.rs`, which names the writer only when the reader had no grant.
- AC-4: the existing absent-profile test.

## S3 request budget

None: no store request is added; the timing is a clock read around a call the search already made.

## Switch

None: a search that does not ask pays one clock read per peer call, which the call dwarfs.

## Risks

Per-thread time of calls on parallel threads is summed. A call that fails still counts, with its time.
