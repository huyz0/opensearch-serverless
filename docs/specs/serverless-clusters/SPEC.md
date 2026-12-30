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
   - **2b, forwards** (AC-10 to AC-13, this part): a slot divert, asked ahead of the stock divert, forwards a request naming only another cluster's names to its owner, with a hop marker carrying the epoch and a fingerprint of (slot count, separator). The owner answers 409 `serverless_slot_moved_exception` when the slot is not its own, and the sender answers 503 to retry. Only the owner asks Java. The moved answer is told by its exception type, not a header, because a divert's refusal carries no headers; an owner answer that is compressed is relayed as sent.
3. **Refusals.** Decided by two reviews and a tie-break on the error shape (`/mnt/project-files/stock-mode/slot-refusals-options.md`, "Decision"). Three parts:
   - **3a, items** (AC-14, this part): an item of `_bulk`, `_mget`, `_msearch` or `_mtermvectors` naming another cluster's name is refused on its own, and the rest are served. Writes to an index this node still holds are refused too when the map places its name elsewhere. Every refusal of another cluster's name, path, item or create, has one reason prefix and names no cluster.
   - **3b, patterns** (dropped): this server refuses wildcard and `_all` index expressions in an index path outright ("use an alias"). Root listings that take patterns (`_cat/indices/a*`, `_resolve/index/*`) stay here and list this cluster's names only (see Risks).
   - **3c, other routes** (AC-15, this part): index names past a root route's first segment (`_cat/indices/<n>`, `_cluster/health/<n>`, `_alias/<n>`, ISM's `add/<n>` and the rest) are placed as a first segment is, and `_reindex` asks both its indices. Next: documents a query refers to, and bodies naming indices (`POST /_aliases` actions, snapshot restore).
   - **3c, continuations** (AC-16, this part; decided by two reviews and a tie-break, `/mnt/project-files/stock-mode/slot-continuation-options.md`, "Decision"): while a map is set, a point in time's id is handed to clients as `<id>.<cluster>`, and a scroll's id carries that form of its view's id. The store keeps the 22-character id; the tag is stripped before any read or release. A search, scroll page, scroll clear or release naming another cluster's id is sent there as the client sent it, marked as a hop. Part 2 (AC-17) splits lists naming several clusters, one question a cluster, and fans `_all` out to every cluster.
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
- AC-8: Under a map, a node creates an index or alias only when its slot is owned by `serverless.clusters.self`, does not move, and was not gained within `serverless.clusters.gain_pause_seconds` plus 10 s for clocks. A name another cluster owns is refused 400 with the reason `the request names indices that another serverless cluster holds`, naming the name and no cluster, so a cluster that owns no slot creates nothing outside its own names. One in a moving slot, on either side, or within the pause, is refused 503, to be retried. While the map set does not read with this cluster's id, every create is refused 503. A backing index follows its stream. The names `.plugins-*`, `.opendistro*`, `.opensearch*`, `.tasks*` and `.ql-*` are each cluster's own and are never refused. Other dot names are placed like any name.
- AC-9: `serverless.clusters.gain_pause_seconds` is a dynamic cluster setting, 330 by default, at least 330 (a forwarded write's 300 s deadline, a register poll and a margin) and at most 86,400. No map, no check: one cluster creates as before.

- AC-10: Under a map, a request whose path's first segment lists only concrete names is placed by them before the catalog or the stock cluster is consulted. When every name's slot is owned by another single cluster, the request is sent to that cluster's origin, marked `x-serverless-hop: <self>;<epoch>;16384/<separator>`, with the client's headers but not its address or certificate headers, and the owner's answer comes back unchanged. When every name is this cluster's, the request stays here. A request naming two clusters' names is refused 400 with the reason `the request names indices that another serverless cluster holds`. A path naming none, a pattern, `_all`, an exclusion, a remote name or more than 64 names stays here (slice 3 refuses them). The names every cluster keeps for itself (AC-8) are dropped from the list. A moving slot is its owner's.
- AC-11: A marked request is never forwarded again. A node whose map does not read answers it 503, and an unmarked request there stays here (its creates are refused, AC-8). A node with no map refuses it 400, as it does a marker that does not read or whose slot count or separator differs. A marker from a later map than the node's is answered 503 to retry. A marked request naming a name whose slot the node's cluster does not own is answered 409 `serverless_slot_moved_exception`. A marker a client sends gains it nothing: it only stops a forward. A relay to the stock cluster drops the marker.
- AC-12: A sender answers an owner's 409 `serverless_slot_moved_exception` with 503 to retry, and relays any other answer, other 409s included. A forward that never connected answers 503 to retry. One whose body was not sent within 300 s answers 504, and one that failed after it was sent answers 502: neither is retried for the client, since the owner may have applied it. A map that changed between placing and sending answers 503.
- AC-13: `serverless.clusters.max_forwards` (default 64, 1 to 4,096, dynamic) bounds a node's forwards in flight, to every cluster together; past it a request is answered 429. A forward reserves a 16 KiB chunk and a 1 KiB peek from the request's memory budget and makes no S3 request. A diverted request binds no path parameter: none left by a worker's earlier request is read against its path.

- AC-14: Under a map, an item of `_bulk` (index, create, update and delete), `_mget`, `_msearch` or `_mtermvectors`, or the index a GeoJSON upload's body names, that names, after any namespace maps it, an index or alias another cluster owns is answered as that item's own 400 `illegal_argument_exception` with the reason `the request names indices that another serverless cluster holds`, naming the name and no cluster; the other items are served, with security on as without. This holds whether the request's path named an index or none, and whether this node holds an index of that name. A name every cluster keeps for itself (AC-8) is served here. Without a map, or while it does not read, every item is served here. The check reads the map in memory and makes no S3 request.

- AC-15: A root route that names indices or aliases past its first segment is placed by that segment as AC-10 places a first segment: forwarded when another single cluster owns every name, refused 400 when two do. The routes are listed in `crates/node/src/plugin_proxy/slots/names.rs` with those whose `{name}` names no index (templates, security entities, models, snapshots, settings). A test lists every route a node registers and fails on a root route with an `{index}`, `{indices}` or `{name}` segment that neither list holds. A `_reindex` whose source or destination is another cluster's name is refused 400 with the reason of AC-14.

- AC-16: While a map reads, a point in time a node takes is answered, listed and echoed in searches as `<22-character id>.<cluster id>`, and a scroll's id carries that form; without a map, or while it does not read, ids carry no tag. The store never sees the tag. A search of a point in time, a next scroll page, a scroll clear, and a point-in-time delete by path or body whose ids all carry one other cluster's tag are sent to that cluster with the body the client sent, marked as a hop, and its answer is relayed. A tag naming no cluster with an origin, or another cluster's tag on a request marked as a hop, answers as a missing view (404) and is never sent on; while the map does not read, a tagged id answers 503. A search of a view is placed from a parse of its body's syntax alone, before any view or document (a `terms` lookup) is read, with security on as without; a map that changes after placing answers 503, never an unscoped search. A delete or clear places every id before releasing any. Without a map a tagged id is read by its own part. Sending one makes no S3 request on the sender.
- AC-17: While a map reads, a point-in-time delete or scroll clear whose ids name several clusters releases this cluster's ids here and asks each other cluster once, marked as a hop, for its own ids, every id placed before any is released; ids that all name one other cluster are sent there whole (AC-16). A delete answers one entry an id, `successful` as the owner answered it; an id whose cluster could not be asked, or did not answer for it, is `successful:false`, never left out, and the delete answers 404 only when every cluster asked answered and none released an id. A clear answers the sum of the freed counts, `succeeded:false` when a cluster could not be asked, and 404 when none was freed. `GET` and `DELETE /_search/point_in_time/_all` ask every other cluster with an origin for its own views and add them to the answer; a `DELETE` asks the others before releasing any view here. A cluster that cannot be asked, answers other than 200, or answers what does not read, fails the answer: its 401, 403, 429 or 503 as it is, else 502; clusters asked before it keep what they released. A refusal made here (the forward cap, a reservation, a map that does not read: 503) is answered as it is. A request marked as a hop asks no other cluster. In a delete or clear, a 200 that does not read is no answer, and a 404 is an answer that none was there, whatever its body. Each answer is read growing to at most 8 MiB, half as much again reserved first; what was not kept is given back at once, a listing keeps its answer and its entries reserved, and a release or clear gives back its question and its answer once read.

## Test plan

- AC-1, AC-2: a table of good and refused values through the setting's check.
- AC-3: the judge over pairs of register values. Each refusal is seen failing with its rule removed. A server test writes a map, then a map whose epoch did not rise, and is answered 400.
- AC-4, AC-5: pure-function tests with pinned slots, and a counting-allocator test of the lookup.
- AC-6: a booted node shows the settings among the defaults, and its update route judges a written map.
- AC-7: the judge over maps with and without gained times. Each rule is seen failing with it removed.
- AC-10 to AC-13: unit tests of placement, the marker and the moved answer. Two clusters of one node each, each on its own root and following its own map, in one process: a create, a write and a read sent to the non-owner are served by the owner. An own name stays local. Two clusters' names are refused. A slot the two maps disagree on answers 503. A client's marker is refused 409. The server test is seen failing with the divert claiming nothing, and with the moved answer relayed as is.
- AC-14: unit tests of the placement of an item's name over a map, without one and with one that does not read. A route test that the router's placement reaches a handler and what it carries. A booted node whose index was made before a map placed its name elsewhere refuses a bulk write, a multi get, a multi search and a multi term vectors item naming it, and serves the item next to it. The server test is seen failing with every name placed here.
- AC-15: unit tests of the root route table. Through two clusters: `_cat/indices` naming the other cluster's index is served by it, both ways. The registered-route test, seen failing with a route taken out of the table. A booted node refuses a reindex from and to another cluster's name, seen failing with the check removed.
- AC-8, AC-9: the create check over a held map: owner, move, pause and its setting, an unreadable map, backing and system names. A booted node refuses a create and an auto-create of another cluster's name, and a create while a slot moves and once it is gained. The server test is seen failing with the check removed.

- AC-16: unit tests of the tag split and join (`oss-format`) and of where a tagged id is served, over a held map, none, and one that does not read. Two clusters of one node each: a point in time and a scroll taken through the non-owner carry the owner's tag, and a search, scroll pages, a scroll clear and deletes by path and body through the non-owner are served by the owner; an own view carries its own tag; an unknown tag and a marked request answer 404. A secured node places a search of another cluster's view before reading it. A `terms` lookup in a forwarded search is read by the owner, and the sender's store meter does not move across a search, a lookup, an unknown tag and a scroll page. The server tests are seen failing with the search, the scroll page and the secured probe not placed, and with the placing parse reading documents.
- AC-17: three clusters of one node each. A listing through each names both views. A delete through the cluster holding neither, naming both, a stray tag and a repeat, releases both by their owners. `DELETE _all` through one releases the other's view. Two clusters' scrolls cleared through the third free both, then 404. With one cluster stopped, `GET` and `DELETE _all` answer 502, and a delete naming its id answers it not released beside a released one. Seen failing with no other cluster asked for `_all` and with no scroll sent on.

## S3 request budget

Unchanged, but for `_all` (AC-17): each other cluster makes its own one listing of its live views, as it would for its own client. A forward makes no S3 request on the sender: it reads the map held in memory and sends the request over HTTP. The owner serves it as it would serve the client. The settings ride each node's existing cluster-register read. An update makes the same one GET and one conditional PUT as any settings update.

## Switch

None. The map does nothing until slice 2 routes by it, and it does nothing while unset.

## Risks

- Questions to other clusters go one at a time: one stuck cluster holds a listing of every view for up to the forward timeout (300 s), and a forward slot with it.
- A tenant is the smallest unit that can move. At about 10M tenants, a slot holds about 610 tenants, and one hot tenant cannot be split.
- The gained time comes from the clock of whoever wrote the map. The judge can only order it, not check it against a clock. A time far in the future pauses creates in the slot until it passes. A time far in the past gives no pause. Every cluster must use the same register poll interval, or the pause must cover the largest one.
- The latest gained time the judge orders against is the replaced map's. A write that drops every time, then moves a slot, may give it an earlier time. Dropping a slot's time ends its pause, so a tool drops a time only once its pause has passed.
- A node follows the map from its register reads and from its own settings writes. An older read applied after a newer write follows the older map until the next read, at most one poll. The gaining side's pause is longer than a poll.
- Until a node's first good register read, it follows no map and creates as one cluster. A node whose first read fails creates outside its slots until a read succeeds.
- The forward cap is per node, not per owning cluster, and is taken before the guard: one slow cluster, or unauthenticated requests naming another cluster's names, can fill it and get other forwards answered 429.
- A 503 to retry carries no `Retry-After` header, since a divert's refusal carries no headers. Clients retrying at once during a rollout should back off with jitter.
- A TLS failure is counted as a failed connect, so a TLS error after the body was sent would be answered 503 to retry.
- The slot divert is mounted on full route nodes (reader, writer and coordinator), as the stock divert is. A node without every role serves another cluster's names locally: its reads find nothing, and its creates are refused (AC-8).
- A forward pays a new TCP (and TLS) connection, since the relay agent keeps no idle connections. This cost is not measured yet; pooled connections are a follow-up.
- An owner sees the sender node's address, not the client's, and a client certificate does not cross the hop. IP rules, audit addresses and certificate authentication at the owner see the sender. Origins should be https while security is on, because the client's Authorization header crosses the hop.
- A path naming more than 64 names, or one that does not percent-decode, is not placed and is served here (AC-10), as patterns are until slice 3b.
- An alias is placed by its own name, as a path is, not by the indices behind it: an alias of this cluster's that points at an index placed elsewhere still takes writes.
- A `_mtermvectors` item naming an index other than its path's is placed, and read, by the name as sent: no namespace maps it.
- An `_msearch` header naming an exclusion, date math or a remote name is placed by that text as if it were a name, until slice 3b places patterns.
- A forwarded root route answers as the owner does: `_cluster/health/<n>` and `_cluster/state/.../<n>` carry the owner's cluster name, uuid and node counts.
- ISM policies, index templates and other root-route objects are per cluster: `_plugins/_ism/add/<n>` reaches the owner, which resolves the policy in its own store. `_index_template/_simulate_index/<n>` stays here and answers from this cluster's templates.
- A list on a root route naming two clusters' names (`_cat/indices/a,b`) is refused 400; before, it listed this cluster's.
- Root listings taking patterns (`_cat/indices/a*`, `_list/shards/a*`, `_resolve/index/*`) stay here and list only this cluster's names.
- `POST /_aliases` adding an index to an existing alias asks no placement, so an alias may come to name indices of two clusters; reads through it here see only this cluster's.
- A divert's refusals are answered before the guard: an unauthenticated client learns that two names belong to two clusters, or that a slot moved, but no cluster id or origin.
- If an origin names the shared endpoint instead of one cluster's route nodes, a forward may land on any cluster and be answered moved at random. Origins name one cluster each.
- Index templates are per cluster: a forwarded auto-create follows the owner's templates, so templates must match across clusters.
- When the owner refuses early (for example 409 moved) while the sender is still streaming a large body, the sender may see a broken connection instead of the answer and answer 502.
- Clusters whose maps differ briefly during a rollout disagree. The epoch, and slice 2's 409 moved, resolve this. A tool writes the new owner first, then the old owner, then the rest.
- A cluster whose map fell behind cannot jump to the others' epoch in one write when a slot moved through it: the judge compares only with the cluster's own last map. The tool writes every intermediate map to every cluster, in order.
- Each cluster keeps its own system indices (AC-8), so a user's Dashboards indices (`.kibana*`, placed like any name) live on the cluster that owns their slot, and a tenant that moves leaves its saved objects behind until slice 4 moves them.
- Cluster ids appear in point-in-time and scroll ids handed to clients, so they should be neutral names, and an id is never reused for another cluster: a client's old id would reach it.
- Every node must run a build that reads tags before a map is set: an older node reading a tagged id finds no view.
- A continuation sent on carries the client's credentials, which must be valid in both clusters; the guard runs on each.
- A node without every role (no slot divert) serves a tagged id by its own part, so another cluster's view is answered missing.
- A search naming no index, through a node that places continuations, keeps a copy of its body, at most 1 MiB (the recorded body's bound) and reserved exactly, to send it on; a longer body is not kept and is refused 413 only when its view is another cluster's.
- The placing parse reads no document: a percolated indexed document stands in as an empty one of version 1. A body whose placing parse fails (a percolate asking another version) is served here, so a search of another cluster's view, sent to a node of another cluster, that asks a version of a percolated document is answered by that node's own parse (usually the document's index is not found there) instead of being sent; send it to the owner's endpoint.
- The Java serverless shell reads the same register. It ignores `serverless.*` keys as it does `serverless.stock.*` today, which is to be confirmed when the shell runs beside it.
