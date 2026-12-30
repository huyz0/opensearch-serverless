# Several serverless clusters behind one endpoint

## Serves

[ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md) section 9's named gap: "several serverless clusters behind one endpoint need a name-to-cluster directory". Route nodes of every cluster must agree which cluster holds a name, at zero S3 requests a lookup, so a name is never created twice.

## Change

Decided by two reviews and a tie-break on the third question (`/mnt/project-files/stock-mode/unlisted-gaps-options.md` and `unlisted-slot-map-options.md`, "Decision"):

- **Tenant key.** A name's tenant key is its prefix before the cluster's separator. A name without the separator has the whole name as its key. A data stream's backing index `.ds-<stream>-<generation>` takes its stream's key.
- **Slot.** The key is hashed into one of 16,384 slots, a format constant.
- **Slot map.** Persisted cluster settings in every cluster, written alike by an operator or a tool:
  - an epoch;
  - the separator;
  - slot ranges, each naming its owner and, while it moves, its target;
  - the origins of the clusters it names.
- **Self.** Each cluster's own id is a set-once setting.
- **Request path.** A route node consults the map before its catalog:
  - a name in a foreign slot is forwarded to the owner, with no catalog read and no question to Java;
  - a name in its own slot takes today's path.

Built in slices:

1. **Settings and the slot function** (this slice, AC-1 to AC-6). The settings, their checks, and the pure function from name to owner. Nothing routes by them yet.
2. **Forward to the owner.** Decided by two reviews and a tie-break on the pause (`/mnt/project-files/stock-mode/slot-forward-options.md`, "Decision"). Two parts:
   - **2a, creates** (AC-7 to AC-9, this part): every catalog a node makes refuses to create a name, index or alias, in a slot its cluster does not own, that moves, or that it gained within a pause. The check sits at the catalog's create and is asked ahead of whichever check a create asks, a stock release's own included. So every path that creates a name is covered, whatever named it: a path, a body, a bulk item, a resize, reindex or restore target, a release. A range whose owner changed carries the time it was gained, so every node, a booted one too, follows the same pause.
   - **2b, forwards** (later): a slot divert, ahead of the stock divert, forwards a request naming only another cluster's names to its owner with a hop marker carrying the epoch and a fingerprint of (slot count, separator). The owner answers 409 with a moved header when the slot is not its own, and the sender answers 503 with a retry. Only the owner asks Java.
3. **Refusals** (later). Refused when they span clusters:
   - patterns, `_all` and lists;
   - `_msearch`, `_mget` and `_bulk` items;
   - aliases across owners;
   - resize, reindex and restore targets on another cluster.
4. **Slot moves** (later). These run on the release copy machinery. A health scan of the catalog runs when a map loses slots, and the epoch and digest are exposed.

Not changed: with `serverless.clusters.slots` unset (the default), nothing reads these settings, and a route node is today's node.

## Acceptance criteria

- AC-1: `serverless.clusters.slots` holds `<epoch>;<separator>;<ranges>`.
  - The epoch is a whole number of at least 1.
  - The separator is empty or 1 to 8 of `-_.~`.
  - The ranges, separated by `;`, each read `<lo>-<hi>=<owner>` or `<lo>-<hi>=<owner>><target>`. Together they cover slots 0 to 16,383 in order, each exactly once, in at most 1,024 ranges.
  - Each cluster id is 1 to 32 of `a-z0-9-`, and a target differs from its owner.
  - Any other value is refused 400 naming the setting.
- AC-2: `serverless.clusters.origins` holds `<id>=<origin>` pairs separated by `,`, at most 64. Each origin has the scheme `http` or `https`, a host and a port, and no path or userinfo. An id appears once. `serverless.clusters.self` is a cluster id. Any other value is refused 400.
- AC-3: An update that writes these settings is judged against the register's value in the same attempt that swaps it, and refused 400 with nothing written when any of these holds:
  - `self` changes once set;
  - the slots' epoch does not rise while the value changes, the separator changes once a map exists, or the map is removed once set;
  - a moving slot changes its target, or finishes at its target and starts another move, in one write: a move ends at its target or back at its owner before another starts;
  - a slot's new owner is neither its old owner nor its old target;
  - the map names a cluster that `origins` lacks, or is set while `self` is unset or missing from `origins`.
  - A first map may give any slot to any cluster it names. So may a map replacing a held value that no longer reads, so a broken register can be mended, though it still raises the epoch and keeps the separator where those still read.
  - The epoch is at most 2^53. A map written at 2^53 can never change again, so a tool raises the epoch by one each change.
  - Every refusal names `serverless.clusters.slots` or the setting it concerns.
  - The three settings are admin-only under security, and a snapshot restore never writes them: a snapshot's map and id are another time's or another cluster's.
- AC-4: A name's tenant key is the part before the first occurrence of the separator when that part is not empty, otherwise the whole name. A name starting `.ds-` is first cut to its stream: without the prefix and its last `-` part (OpenSearch's `.ds-<stream>-<generation>`), so a stream and its backing indices share a key.
- AC-5: A key's slot is FNV-1a 64 of its UTF-8 bytes modulo 16,384. The test pins five keys' slots, so a change to the function fails it. The owner and target of any slot are found in the map without allocating.
- AC-6: The settings are dynamic and registered on every node that serves the cluster settings update route, so `GET _cluster/settings?include_defaults=true` shows them. No new environment variable is read.

- AC-7: A range may end `@<millis>`, the time its owner gained it: a whole number up to 2^53, refused 400 otherwise. A write that changes a slot's owner gives it a gained time no earlier than the latest the replaced map holds. A slot keeping its owner keeps its gained time or drops it. Otherwise the write is refused 400 naming `serverless.clusters.slots`.
- AC-8: Under a map, a node creates an index or alias only when its slot is owned by `serverless.clusters.self`, does not move, and was not gained within `serverless.clusters.gain_pause_seconds` plus 10 s for clocks. A name another cluster owns is refused 400 naming that cluster, so a cluster that owns no slot creates nothing outside its own names. One in a moving slot, on either side, or within the pause, is refused 503, to be retried. While the map set does not read with this cluster's id, every create is refused 503. A backing index follows its stream. The names `.plugins-*`, `.opendistro*`, `.opensearch*`, `.tasks*` and `.ql-*` are each cluster's own and are never refused. Other dot names are placed like any name.
- AC-9: `serverless.clusters.gain_pause_seconds` is a dynamic cluster setting, 330 by default, at least 330 (a forwarded write's 300 s deadline, a register poll and a margin) and at most 86,400. No map, no check: one cluster creates as before.

## Test plan

- AC-1, AC-2: a table of good and refused values through the setting's check.
- AC-3: the judge over pairs of register values. Each refusal is seen failing with its rule removed. A server test writes a map, then a map whose epoch did not rise, and is answered 400.
- AC-4, AC-5: pure-function tests with pinned slots, and a counting-allocator test of the lookup.
- AC-6: a booted node shows the settings among the defaults, and its update route judges a written map.
- AC-7: the judge over maps with and without gained times. Each rule is seen failing with it removed.
- AC-8, AC-9: the create check over a held map: owner, move, pause and its setting, an unreadable map, backing and system names. A booted node refuses a create and an auto-create of another cluster's name, and a create while a slot moves and once it is gained. The server test is seen failing with the check removed.

## S3 request budget

Unchanged. The settings ride each node's existing cluster-register read. An update makes the same one GET and one conditional PUT as any settings update.

## Switch

None. The map does nothing until slice 2 routes by it, and it does nothing while unset.

## Risks

- A tenant is the smallest unit that can move. At about 10M tenants, a slot holds about 610 tenants, and one hot tenant cannot be split.
- The gained time comes from the clock of whoever wrote the map. The judge can only order it, not check it against a clock. A time far in the future pauses creates in the slot until it passes. A time far in the past gives no pause. Every cluster must use the same register poll interval, or the pause must cover the largest one.
- The latest gained time the judge orders against is the replaced map's. A write that drops every time, then moves a slot, may give it an earlier time. Dropping a slot's time ends its pause, so a tool drops a time only once its pause has passed.
- A node follows the map from its register reads and from its own settings writes. An older read applied after a newer write follows the older map until the next read, at most one poll. The gaining side's pause is longer than a poll.
- Until a node's first good register read, it follows no map and creates as one cluster. A node whose first read fails creates outside its slots until a read succeeds.
- Clusters whose maps differ briefly during a rollout disagree. The epoch, and slice 2's 409 moved, resolve this. A tool writes the new owner first, then the old owner, then the rest.
- A cluster whose map fell behind cannot jump to the others' epoch in one write when a slot moved through it: the judge compares only with the cluster's own last map. The tool writes every intermediate map to every cluster, in order.
- Each cluster keeps its own system indices (AC-8), so a user's Dashboards indices (`.kibana*`, placed like any name) live on the cluster that owns their slot, and a tenant that moves leaves its saved objects behind until slice 4 moves them.
- The Java serverless shell reads the same register. It ignores `serverless.*` keys as it does `serverless.stock.*` today, which is to be confirmed when the shell runs beside it.
