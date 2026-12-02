# A change hint is passed on, so every node hears it and the poll is a safety net

Builds on [meta-change-hint](../meta-change-hint/SPEC.md). That hint went from the node that made the change to at most 256 peers and stopped there: at 10,000 nodes 97% of nodes learned of a settings change only at their poll (now every 10 s, 6 GET a node a minute). Huy (2026-12-02): S3 cost matters a lot, consistency too, so propagation must be robust, reliable and scalable, and state, metadata and settings management together may cost just under 1% of the total.

Decided by two independent reviews, briefed with the code and the options and not a conclusion: both chose a relayed hint with ids and a hop budget, a pull-based repair for what it misses, and a slow poll as the last net. This spec is the first of two slices; the repair and the slower poll are the second.

## Change (slice 1: the relay)

- The hint carries an `id` (chosen at random by the node that made it, never 0) and a `ttl` (hops left). An older node's hint has neither and is read as a single message that is neither deduplicated nor passed on; the wire stays one action.
- The node that made a hint sends it to `ORIGIN_FANOUT` (24) random live peers with `ttl = HOPS` (8). A node that gets a hint it has not seen (`Seen`, the last 4,096 (topic, id) pairs) reads it as before and, with hops left, passes it to `FANOUT` (12) random live peers with `ttl - 1`. A hint seen before is dropped without a read. A node passes on a topic it holds no read for too, so a plugin's topic crosses nodes that do not run the plugin.
- A node that passes a hint on once to k random peers leaves about `e^-k` of the cluster untold: 6 nodes in a million at k = 12. The repair (slice 2) and the poll cover them. A cluster of at most 64 nodes is sampled from the whole list; a larger one by drawing random indexes, so choosing peers costs O(k), not O(nodes).
- Sending stays on the node's one hint thread, one topic at a time, 500 ms a peer at most, never on a request. Hints that queue while one is sent go out together (one a topic, at most 64).
- The hint is signed with the transport secret as before: a node outside the fleet cannot send or pass one. A forged or replayed hint can cost one read a gap per topic, no more.
- No switch: the hint only hurries a read the poll would make; the relay adds messages only when someone changes settings, a monitor or a plugin topic.

## Acceptance criteria

- AC-1: the hint message round-trips its topic, id and hops, and an older node's message (topic only) reads as id 0, hops 0; an id with no hop count is refused.
- AC-2: a hint not seen before is read and passed on with one hop less; one seen before is neither read nor passed on again, and the same id on another topic is another hint.
- AC-3: a hint with no hops left or no id is read and not passed on, and an id of 0 is never deduplicated.
- AC-4: a topic this node holds no read for is still passed on.
- AC-5: over 3 to 10,000 nodes, a hint reaches all but at most 1 in 1,000 nodes (or one node) in at most 8 hops, with at most `n * FANOUT + ORIGIN_FANOUT` messages.
- AC-6: choosing peers never repeats one, never picks this node or a revoked lease, and tells every live peer of a cluster smaller than the fanout.

## Cost at 10,000 nodes (arithmetic, not measured)

- S3: none added. A hint costs each node the one read its poll would have made, once per change.
- Messages per change: at most 12 sends and about 12 receives a node (about 120,000 cluster-wide, each about 100 bytes plus the signature), 11 of the 12 receives dropped by the id with a MAC check and a hash lookup; one read. A settings change is rare, so the steady cost is nothing.
- Memory: 4,096 ids, 32 KiB a node. One more thread only while a hint is being sent.
- Staleness: at most 9 hops of one round trip each (not measured live); the poll bounds a lost hint.

## Next slice

A repair for what a hint misses (a node that was down, partitioned or unlucky): each topic's generation rides on a message peers already exchange, and a node that sees a higher one reads. That is what lets the settings poll slow from 10 s to minutes, bringing the steady cost of settings propagation under Huy's 1%.
