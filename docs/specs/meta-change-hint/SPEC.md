# A change to settings or schedules is read by peers now, not at their poll

## Serves

The rule that requests scale with nodes and bytes, and the question of how late a node sees a change. The cluster settings register is polled every 10 min (30 s before the hint, 10 s before the relay) and the schedulers' registries every 300 s (`OSS_SCHEDULER_REFRESH_MS`), so a monitor created on one node starts on another up to 5 minutes later, and a refresh-visibility change up to 30 s later.

## Change

One generic mechanism for the core and for plugins, not a hint for each feature.

- A **topic** is a string: `core/cluster-settings`, `core/schedules`, and `<plugin>/<what>` for a plugin's own. A node holds a registry of topics, each with the read its poll would make (`Topics::register(topic, gap, reread)`, at most 64 topics, a name up to 128 bytes). A new topic is a registration; the wire message (`internal:serverless/meta/changed`, a signed transport call carrying only the topic string) never changes.
- `oss_meta` calls a process-wide hook (`set_change_hook`, `announce_change(topic)`) after a cluster settings write lands and after a schedule registration or a monitor change lands. Anything above it names more topics through the same call. A process that sets no hook (tests, tools) is unchanged.
- A node installs its hook at start for the store it writes through (`install_change_hook(store, hook)`), and its writers announce with that store (`announce_change_in(store, topic)`). A change reaches the hooks installed for the writer's store. When none is, it reaches the one installed if the process holds only one, so a process with one node is told of every change whatever store wrote it, as before, and a writer on a store the node did not install for loses nothing. With several nodes in one process (the in-process test suites), a change reaches only the node that wrote it, and one no node wrote reaches none. A hook set for every store (`set_change_hook`, tools and tests) hears every change. The node's handle removes its hook when the node drops.
- A node sets the hook at start. On a topic it applies the read to itself at once and sends the hint to random live peers, who pass it on (see [meta-hint-relay](../meta-hint-relay/SPEC.md); 500 ms a send) from a thread of its own, hints arriving while one is being sent going out together, one a topic (at most 64 queued, the rest left to the polls).
- A peer runs a topic's read at most once a second (the first now, the rest as one when the second ends). A topic it has no read for is answered `false` and costs nothing.
- Core topics: settings runs the cluster-settings poll's own read now; schedules makes the alerting, AD and ISM loops refresh at their next tick (5 s at most) instead of at their period.
- The hint is advisory. Polling is unchanged and is the fallback: a missed hint, a Java peer (no such action) or a node with no peers costs nothing. A hint adds no steady request: each hint costs the reads the poll would have made, once, on each peer.
- No switch: the downside is nil, a read the poll was going to make is made earlier.
- Plugins: the node's `Topics` is the registry a plugin registers on. Reaching it through the plugin host (a `meta.topics` operation over `oss_ext`, so every tier registers and announces a topic by the same call) is the next slice; the wire and the registry need no change for it.

## Acceptance criteria

- AC-1: a landed cluster settings write and a landed schedule registration each reach the process's hook once, with their topic.
- AC-2: the hint message round-trips a topic and refuses an empty, over-long or truncated one.
- AC-3: a peer runs the read registered for the topic named and no other, answers `false` for an unknown topic, and a malformed hint runs none.
- AC-6: topics are bounded: an empty or over-long name and a 65th topic are refused, and a held topic can be replaced.
- AC-4: hints inside the one-second gap cost one read now and one when it ends.
- AC-7: with two hooks installed for two stores, a change written through one store reaches that store's hook only, and a change through a store neither names reaches neither; once one handle drops, the hook left hears changes through any store and the dropped one hears nothing more.
- AC-5: a scheduler told to refresh reads what a peer registered at its next tick, inside its refresh period.

## S3 request budget

None steady. A hint costs each peer one settings GET or one scheduler refresh (marker, bitmap, shard reads: see registry-active-shards), at most once a second, only when someone changed settings or a monitor. Sending is transport, not S3.

## Risks

A burst of monitor edits makes every node refresh once a second at most. Hints are signed with the transport secret, so a node outside the fleet cannot send one.
