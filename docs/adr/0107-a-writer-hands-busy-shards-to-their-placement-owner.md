# 0107: a writer hands busy shards to their placement owner

**Status:** Accepted after independent review, 2026-12-02

## Context

Placement is rendezvous over the live writers, and a shard head, once won, stays with its holder ([writer holder forward](../specs/writer-holder-forward/SPEC.md)). Searches already scale out: whichever node a balancer picks coordinates the search and reads every shard from the object store. Writes do not. A node that joins a loaded fleet takes none of the shards being written; about one in `n + 1` of them is now placed on the joiner, so their writes go entry node, joiner, old holder, one hop more, for as long as the old holder lives. Measured (three nodes under write and search load, a fourth joins, emulator with the Java latency profile, three runs): the joiner held 0 of 48 shards 30 s later and 7 shards' writes double-hopped. Idle-shard hand-off ([writer hand-off](../specs/writer-hand-off/SPEC.md)) moves only idle shards of a capped node, and is off.

## Decision

A writer hands back a busy shard to its placement owner ([placement-hand-back](../specs/placement-hand-back/SPEC.md)): after each lease refresh, at most 8 shards a pass, written in the last 60 s, whose placement owner over the unrevoked writers is another node that has been a member for one lease lifetime, is unexpired and has room. A target's room is shared among the writers sending to it; a pass stops after a twelfth of a lease lifetime (at least 50 ms); a failed move backs off exponentially. A move publishes the shard, gives its head back (the existing conditional release) under the shard's quiesce and lock, marks the slot moved, and forwards any group that waited, whole, to the new owner, which takes the head on that write. For 30 s the old holder answers a write for that shard as not its owner (the transport's not-owner mark), so a sender that remembered it as holder takes or forwards correctly and no two nodes bounce a forward between them.

Placement of the held shards written lately is hashed after a membership change and every 10 lease lifetimes without one, at most once a lease lifetime: about 0.12 ms a held shard at 1,024 writers.

The setting `serverless.placement.hand_back.enabled` (`OSS_HAND_BACK`) is **off** by default: the move has a measured downside.

## Measurements

From [VERIFIED.md](../specs/placement-hand-back/VERIFIED.md), provisional (debug build, emulator, one 4-core machine): with the setting on the joiner held 7 shards from 8 s after joining, misplaced shards went 7 to 0 of 48, no request failed and no LIST was added. Write p99 over the 30 s after the join rose from 251-293 ms to 490-619 ms while shards moved and was equal in the last 10 s (225-234 against 231-244 ms). Requests: 5 on the holder and 15 for the taker's first write per shard moved (rows `placement.hand_back.*`), about 11 GET and 5 PUT more than a forwarded write; nothing idle, nothing per refresh. Re-run after review fixes (a pass time budget, a target's room shared among its senders, backoff on a failed move, the depth-1 write path stepping aside for a quiesce): write p99 over the 30 s after the join 429-445 ms, last 10 s 233-325 ms, the same shards moved, nothing failed.

## Consequences

- With the setting on, a join gives the joiner its share of the busy shards within about two lease refreshes, and the extra hop goes away. Cost per join is about `busy shards / (writers + 1)` moves, once.
- A moving shard pauses its writes for the release and the new owner's take (about 0.3 to 0.5 s here). This is why the default is off, as for hand-off.
- A proactive reaper that took a dead node's shard without being its placement owner causes a second move; a node retiring gracefully is a placement owner until its lease goes and may be handed a shard it gives back.
- No format, fencing or wire change: the release and the take are the existing head operations, and the not-owner mark is the existing one.
- What would flip the default: the owner's decision, or a move whose write p99 stays within 5% (for example the new owner opening the shard before the holder lets go).
