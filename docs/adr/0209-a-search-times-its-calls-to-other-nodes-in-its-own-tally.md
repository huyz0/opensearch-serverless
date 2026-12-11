# 0209: A search times its calls to other nodes in its own tally

**Status:** Accepted after two independent reviews (2026-12-11), briefed with the diff and not the conclusion. They found a JSON escaping fault and `slowest_node` able to name the overflow bucket, both fixed with tests, and a per-call allocation, removed.

## Context

A search runs wholly on one node, but a reader without a grant waits on a round trip to a shard's writer. That wait was inside the coordinate or shard time of the profile with no name on it. The request's tally ([ADR 0061](0061-a-request-reports-its-own-store-requests.md)) is the place the other numbers already live.

## Decision

- The tally gains a small list of legs by node name: calls and summed wall nanoseconds, at most 8 names and one `others` entry. A call is timed by a guard on the thread that waits, and only when that thread works for one request.
- `profile.serverless` lists the legs slowest first as `nodes`, and `slowest_node` names the slowest named node.
- Only the reader's ask to a writer is timed in this slice.

## Refused

- Timing the overlay builder's background fetches against a search: they serve many searches.
- Carrying the peer's own breakdown on the tail reply: its wire shape is shared with the Java shell.
- A leg per node without a bound: a request that calls many nodes would hold unbounded memory.

## Consequences

- A request with a tally pays one clock read per peer call and one short lock; the name is copied at most nine times.
- The time includes the network, the peer's work and decoding; calls that fail count.
