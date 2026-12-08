# A plugin names its own change hints

## Serves

The cost rule that requests scale with nodes and bytes, and the rule that metadata work is neither many S3 requests nor heavy CPU. A plugin that keeps schedules or policies in state others poll (alerting, ISM, anomaly detection) reads that state at a 300 s refresh, so a change takes up to 300 s to be seen on another node. The core's change hint ([meta-change-hint](../meta-change-hint/SPEC.md)) is one signed transport call carrying a topic name; this lets a plugin use it without a hint of its own per feature. Proposal and cost table: [ADR 0080](../../adr/0080-one-plugin-system-three-tiers.md), section 5, amended by the proposal Huy approved on 2026-12-02.

## Change

- A new capability `meta.topics` (native and WASM; an out-of-process plugin has no host capability) opens two host operations, `meta.register` and `meta.changed`. Their input is the topic's name alone: at most 48 bytes of lower-case letters, digits, `.`, `-`, `_`, never `..`. Neither spends a call budget.
- The node files a topic as `plugin/<id>/<name>` in the registry the core's topics are in, so one hint on the wire serves both and a plugin cannot name another plugin's or a core topic. A plugin holds at most 8 topics; the node holds at most 64 in all (the registry's bound), shared with the core.
- A peer's hint becomes one `meta.changed` lifecycle event, delivered to the plugin that registered the topic and to no other. The event's index is the topic's name and its tenant is empty. The plugin lists `meta.changed` in its manifest events, then re-reads its own state with `state.read`, charged to its call budget as before.
- A plugin names a change with `meta.changed`; the node sends one hint. Announcing and receiving each run at most once a gap per topic: the first now, the rest as one when the gap ends. The gap is the cluster setting `serverless.plugins.hint_gap_millis`, default 10,000, never below 1,000.
- Registration happens during any call, the first being the plugin's `node.started` event. Polling stays the fallback: a dropped hint or a node that missed it still reads at the next poll.
- A manifest may name up to 8 `topics` (the same name rule), which the host registers at load, so a plugin with no host call (an out-of-process one) takes part without a capability. The key needs the `lifecycle` point and the `meta.changed` event, since that is how a peer's change reaches the plugin.
- `POST /_plugins/_serverless/plugins/{plugin}/topics/{topic}/_changed` names a declared topic changed. It creates no topic: a topic the manifest does not declare, or a plugin that is not ready, is 404. It needs the cluster permission `cluster:admin/plugins/topic_changed`, which no ordinary role holds; a role that holds it may name any plugin's declared topic (see below).
- Not in this slice: binding the route's caller to one plugin (the damage of a caller naming another plugin's topic is one extra read a node a gap, with no data), and a change carried in a plugin's reply. Alerting, ISM and anomaly detection are built in and already use the core's `core/schedules` hint, so they need no plugin topic.

## Acceptance criteria

- AC-1: `meta.topics` is a capability a native or WASM plugin may be granted and an out-of-process plugin may not.
- AC-2: a topic's name is short and plain, so it cannot climb into another plugin's or the core's topics; one that is not is refused before the node sees it.
- AC-3: `meta.register` and `meta.changed` need the grant, spend no budget, and reach the node with the plugin's id and the name; every other operation goes to the backend behind.
- AC-4: a peer's change reaches the plugin that registered the topic as one `meta.changed` event, and no other plugin, and only if it subscribed to the kind.
- AC-5: a plugin holds at most 8 topics, registering one again costs nothing, and a node whose registry is full refuses the registration.
- AC-6: a plugin that names a topic changed 50 times in a gap causes one hint now and one when the gap ends; a gap below the floor is the floor and an unset one is 10 s.

- AC-7: a manifest's `topics` are read in order, need the lifecycle point and the `meta.changed` event, are at most 8, plain and not repeated, and the host registers them at load.
- AC-8: the route names a declared topic changed and refuses (404) an undeclared topic, an unknown plugin and a name that is not plain.
- AC-9: the route needs its own cluster permission and only POST.

## S3 request budget

None added: the announce is a transport call, the event is an in-process queue entry, and the read a plugin does after it is its own `state.get`, one a peer for a change and at most one a gap for a topic changing without pause (6 a minute at the default, 60 at the floor). An idle plugin makes no request, starts no thread and holds no timer; a thread exists only while a gap is being waited out.

## Switch

`serverless.plugins.hint_gap_millis` sets the gap, read at node start. The capability is on for every plugin that asks for it and the policy grants; a plugin that does not ask sees nothing. No switch to turn hints off: they have no downside, and polling is unchanged.
