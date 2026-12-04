# 0120: The janitor reuses its pin snapshot across passes, behind a setting default off

**Status:** Accepted after two independent reviews, 2026-12-04. The subagents were briefed with the code and four options (leave as is, reuse per node, one node reads and publishes a digest, read only when a blob could be deleted), not the author's choice. Both returned accept with changes for per-node reuse, default off; their changes are in the [spec](../specs/janitor-pin-reuse/SPEC.md).

## Context

Every node that takes writes runs a janitor pass each minute, and whenever one of its shards published a commit the pass reads every live point-in-time view (a LIST page per 1,000 and a GET each) and every snapshot (the same). Nothing coordinates this across nodes, so the cost is nodes x (views + snapshots) a minute: about 3,200 requests per node-pass at 3,000 views and 200 snapshots, about 320,000 a minute across 100 nodes (provisional arithmetic). Above `janitor_max_views` the pass deletes nothing, by design.

## Decision

1. A node may keep its pin snapshot for up to `serverless.janitor.pin_reuse_millis` (node scope, dynamic, default 0, which keeps today's behaviour exactly).
2. The collector's guard on the reuse path is a sequence number, not a clock: a blob first seen under snapshot k is deleted only under a snapshot after k. The reviews showed a backward wall-clock step defeats a timestamp rule.
3. A shard kept by a pin under a reused snapshot is swept again under the next fresh snapshot. A failed or over-cap refresh drops the snapshot and is never the fallback. Reuse is the janitor pass only.
4. Rejected: a shared digest (a point-in-time record holds file lists up to 16 MiB each, so a digest is as large as all of them, and it adds a publisher and failover); reading only when a blob could be deleted (on a busy node some shard always has an aged blob, so it returns to today's cost).

## Consequences

- **Cost:** fewer requests by the window's ratio (a 300 s window cuts the pin reads by 5x). No new request kind, no LIST added.
- **Downside:** a deletion waits up to the window longer, so garbage is kept longer. Data is never deleted earlier than today.
- **Default:** off until the request counts and a crash, point-in-time and snapshot run at 300 s pass, per the switch rule.
