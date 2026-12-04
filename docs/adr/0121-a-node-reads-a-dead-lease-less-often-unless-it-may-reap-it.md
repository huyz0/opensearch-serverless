# 0121: A node reads a dead lease less often unless it may reap it, behind a switch default off

**Status:** Accepted after two independent reviews, 2026-12-04. The subagents were briefed with the code and the problem, not the author's choice. Both returned accept with changes for a node-local held copy; their changes are in the [spec](../specs/dead-lease-read-backoff/SPEC.md).

## Context

A dead lease that names write-log epochs is never pruned, and every node reads it on every refresh ([ADR 0015](0015-cluster-crate-and-node-leases.md)). Proactive takeover ([ADR 0021](0021-proactive-takeover-from-the-node-log.md)) ends the read once the reapers have taken and collected the log, but not when no reaper can act. At 200 nodes refreshing every 20 s that is about 36,000 GETs an hour for each such dead node (provisional arithmetic).

## Decision

1. A node may hold the dead copy it read and read it again after half the time the node has been dead, at most one lease lifetime, less a per-pair share of a quarter. Newly dead nodes are read every refresh.
2. A node that may reap the dead node reads it fresh. This is decided after the refresh has built its new live view, by `ProactiveTakeover::may_reap`: the first `reapers + 1` under the Rust-build filter or none, covering `due` and the log collector with a spare rank.
3. A snapshot made from a held copy carries the copy's age; adopting a peer view clears held copies. No format change.
4. The switch is `OSS_DEAD_LEASE_BACKOFF`, default off until the saved reads are measured on a fleet.

## Rejected

A shared digest of dead leases (one reader, no per-node GET) is stronger but changes a blob the Java side shares; it is the follow-up once the Java decoder is checked. Deciding the exemption from the previous view was unsound: a reaper that moves up in the same refresh would act on a stale copy.

## Consequences

Non-reapers see a recovered node live up to one lifetime later; reapers act on a fresh read and fencing stays by conditional create. Off, behaviour and request counts are today's.
