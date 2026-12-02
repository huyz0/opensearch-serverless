# One node of the fleet drains the reclaim queue

## Serves

Invariant I-1 (idle makes no request) and the request-cost rule that requests scale with nodes and bytes, not with the size of the fleet doing nothing. Measured on three nodes over RustFS (provisional): every node listed `reclaim/` once a minute with nothing queued, one LIST a node a minute, which grows with the fleet.

## Change

The reclaim drain timer drains only on ticks its node is designated: the live ingest member that ranks first by rendezvous on the fixed name `reclaim-drain` (the way the tombstone sweep and the orphan sweep choose theirs), read from the members the dead-log thread last saw. A node that has seen no members yet does not drain. A drain is already safe to run on any node (every step is conditional), so the gate changes who asks, not what is reclaimed; a death moves the role at the next refresh, and intents wait in the queue meanwhile. With no gate set (library users, the existing tests) every tick drains as before.

## Acceptance criteria

- AC-1: of a 50-node fleet, exactly one node's gate is open.
- AC-2: a node that has seen no members does not drain.
- AC-3: when the designated node leaves the members, another node's gate opens and the one that left closes.

## S3 request budget

Row `reclaim.drain.idle.listing_nodes`: 1. An idle fleet's reclaim cost falls from one LIST a node a minute to one LIST a minute.

## Switch

None: no downside (intents are delayed only by the lease refresh when the drainer dies), so by the rule none.
