# 0906: The state role splits its keys into ordered ranges, one Raft group each

**Status:** Accepted for the branch `feature/ebs-mode` (ADR 0900 slice 6, [ADR 0902](0902-the-state-role-is-a-raft-group-of-registers.md) S8 step 6), 2026-12-11, after two independent design reviews. Both found the same two data-loss cases (an empty child that elects, the root being a splittable range) and the same gaps; they split on how the child gets its data (review A: a network seed with a digest in `Init`; review B: a local cut). A third, tie-break review briefed with both options picked the **local cut** (2 to 1): the cut is a pure function of the parent's log, so no copy can be partial, and it adds no transfer path, sender authentication or leader-side buffering of a large cut (ADR 0004).

## Context

One group serves every register today. ADR 0900 section 3 says the state role is an ordered-range multi-Raft: a root group holds the range map, each range is a Raft group, a prefix listing touches only the overlapping ranges. Membership change ([ADR 0905](0905-the-state-group-changes-its-members-one-server-at-a-time.md)) already moves a range's replicas. What is missing is how a group learns its bounds, how a range splits without losing or duplicating a key, how a client finds the range, and how one node runs many groups.

## Decision

### R1. A range is a group; its id comes from the parent and the split

A range is a Raft group with a numeric id, never reused. The transport frame already carries `group`; a node keeps a set of groups and routes by it; a group's directory is `<dir>/g<id>/`. The id of a child is `(parent id << 32) | (low 32 bits of the Split entry's log index)`, unique with no allocator because a parent's log index is never reused; a directory that already exists is never recreated. Group 1 is the root. The first data range is group 2, created at bootstrap together with its `ranges/` entry.

### R2. Bounds and a pending split are replicated state of the group

A data range holds `[start, end)` (byte order; empty `end` = unbounded) and at most one **pending split** `{at, child, replicas}`, as state outside Kv changed only by log entries (`Op::Range(RangeOp)`): `Init { start, end }` as entry 1 of a range, `Split { at, replicas }`, `Shrink { child }` (a no-op unless that split is pending), `CancelSplit { child }`. A create, swap, delete or read for a key outside the bounds, or in a frozen part, is refused at apply time with `Reply::WrongRange { start, end, epoch }` or `Reply::Moving { at, child }` and changes nothing, so every replica agrees; the leader also refuses at propose time. Both are **definite** (nothing applied). `epoch` is the log index of the entry that last changed the bounds. **Bounds and the pending split are in the snapshot meta and the digest** (WAL tag and version bump), so a replica restored from a snapshot taken between Split and Shrink keeps the freeze. `List` and `Changes` replies carry the range's bounds, so a client continues from the reply's `end`, never from a cached one. `Shrink` emits no feed event.

### R3. The root holds only the map

The root (group 1) is **not a data range**: it has no bounds, never splits, and holds only registers under `ranges/`. One register per range at `ranges/<start>` (`ranges/` alone for the range starting at the empty key) whose value is `(range id, replicas)`; **`end` is not stored**, it is the next key. Lookup of a key is "the last `ranges/` key at or before it". The map is advisory: the range's own bounds decide (R2), so a stale map costs a retry, never a wrong answer. A map entry is written after the group it names is serving, and the create of `ranges/<at>` (a CAS) is the **commit point** of a split.

### R4. Split: freeze, cut locally, commit in the root, shrink

1. The leader of R, once its own term's first entry has applied and with **no member change uncommitted**, proposes `Split { at, replicas }`; `replicas` must be a subset of R's voters at that index (a split that would exceed `serverless.state.max_groups` on a node is refused at propose time, where capacity is reserved). On apply every replica records the pending split and **freezes** `[at, end)`. A member change of R is refused while a split is pending.
2. **The child is cut locally.** Each replica named in `replicas` creates the child group from its own Kv at the Split index (the content is fixed by the log and frozen), as a directory made atomically with a snapshot at **index 1, term 1** carrying `Init { at, end }` and the cut; a crash mid-way leaves no child (the trailer is the commit marker) and boot redoes it from the pending record. Because the child's log starts at 1, only a replica that holds the cut can match or win an election: a replica without it (down, wiped, restored) gets the child by InstallSnapshot, and a child replica is never created empty from a bootstrap list.
3. When a **quorum of the child's replicas** are seeded and it has a leader, the driver creates `ranges/<at>` in the root. `Exists` with an equal value counts as success. If the child never gets there the driver, after a limit, tombstones `ranges/<at>` (a CAS that then makes the create impossible) and proposes `CancelSplit`, which lifts the freeze; abort and commit cannot both win.
4. The leader proposes `Shrink { child }`: R's end becomes `at`, the frozen keys are dropped. Only after step 3.

Conditions from the tie-break review: (a) a replica cuts the child only while its own applied or installed state still holds the pending-split record and the child directory is missing; a replica already past `Shrink` never cuts and waits for InstallSnapshot from the child's leader; (b) a seeded child serves and accepts no writes until `ranges/<at>` exists in the root, and after a cancel or tombstone its directory is deleted; (c) the cut's digest and length are in the pending-split record, the child's snapshot digest must equal it, and a replica whose cut differs refuses to start (planted fault: a replica cuts after a post-split write slipped past the freeze); (d) a child replica not among R's voters at the Split index is never created except by InstallSnapshot; (e) the simulation holds that an empty replica never wins against the index-1 snapshot.

Every step is idempotent and replicated (the pending split in R's log and snapshots, the child by its directory, the root entry by its key), so a new leader of R, or a restart, resumes from the pending record. The split driver is a thread beside the group's driver and never blocks it. At most one split in flight per range. Splits start by operator call; size or load triggers are settings, off by default.

### R5. Reads and listing

A key read or write goes to one range: a `WrongRange`, `Moving` or unreachable answer refreshes the client's map. A listing of a prefix visits the overlapping ranges in order, each by ReadIndex, continuing from the `end` each reply reports. The key sets of ranges are disjoint at any instant, so a key is seen at most once per range visited; **a listing is linearizable per range, not one snapshot across ranges** (callers need only per-key linearizability, ADR 0900).

### R6. The change feed

Each range has its own feed. After a split the child's feed starts at its cut (floor 1), so a reader of the moved keys gets `TooOld` and resyncs from the head (the existing path); the feed is therefore **at-least-once** across a split. `Shrink` emits no event, and a feed reply near the end of a shrunken range carries the bounds.

### R7. Node: many groups, bounded

A node holds a `GroupSet` (id to service). A message for an unknown group from an authenticated member of that group's configuration starts it as a joiner (ADR 0905 M3a) rather than being refused, so a replica that missed a split still gets its child; a frame from anyone else is refused. One driver thread and queue per group as today, capped by `serverless.state.max_groups` (default 64) and a byte cap on total Kv; election timeouts are jittered by group id. A shared driver for many groups and quiescing of idle groups are follow-ups: the first build costs a heartbeat per range per tick. Zero S3 requests.

### R8. Not in this slice

Merge, load-based split points, automatic moves, leases, follower reads, automatic split triggers, a cheaper static pre-split by key family (possible with the same bounds).

## Build order

6a (state crate, simulation): `Op::Range`, bounds and pending split in snapshots/digest/WAL, `WrongRange`/`Moving`, the local cut at index 1, a stub root register for create/tombstone, split under crashes, partitions, loss and snapshots with a routing client; planted faults: empty configured child, pending split missing from the snapshot, key served by both ranges, Shrink before a seeded quorum, duplicate child id, CancelSplit after the create. 6b: `RangeClient` with the root map and per-range listing in the sim. 6c: node `GroupSet`, split driver, boot, a real-transport test.

## Addendum: boot and the plugin client

Two independent reviews agreed (no tie-break needed).

- **Boot layout.** A voter opens group 1 (the root: `ranges/*` only, never split) and group 2 (the first data range) on the voter list. Group 2 may start empty from the voter list only on a true first boot, when neither group has a marker or a directory; this is the one exception to R4(d), for group 2 only. Plugin registers go to the data ranges, never to group 1. Existing group-1 plugin data is not migrated: `serverless.state.backend=group` is new and the default is `blob`, so a test cluster on the old layout is wiped.
- **Wipe safety.** Every group has an `.opened` marker beside its directory. A group whose marker exists and whose `identity` is missing is refused, and is never started as a joiner under its old id; `reopen` also scans markers, since a wiped directory is what a directory scan cannot see.
- **Bootstrap.** Any node may run `RangeStore::bootstrap(2)`, because Init applies once and the root create is a compare-and-set. It runs only after the root answered authoritatively with no `ranges/` key, never after a failed reload.
- **Client.** The plugin store is one `RangeStore<NodeGroups>` per node over the voter list (a non-voter calls the voters), replacing the single-group client. Counters stay outside it; the breaker is per group inside `NodeGroups`. A failed reload keeps the cached map. Reloads are single-flight and rate limited; `Moving` retries back off; `NodeGroups` clients are bounded.
- **Root rule.** The root refuses any key outside `ranges/`.
- **Code corrections.** The child directory is `<dir>-g<id>` (not `<dir>/g<id>`); a map value is the 8-byte child id.
- **Unknown groups and orphans (second addendum; two reviews agreed).** A frame for a group the node does not hold starts a joiner only if the sender is a configured peer and the node was told of the split or the root's map names the group; refusals back off. A child directory found at boot that no pending split claims and the root's map never names (two checks) is dropped, keeping its marker. A joiner node is added to a data group with `AddLearner` and receives that group through this path.
- **Child ids** are random 62-bit draws, not `(parent<<32)|index` (that form lost the parent bits at depth two); R1's formula is replaced.
- **Authorization.** The cluster secret authenticates nodes, not callers, so there is no per-key rule: reads and the first-range create are open to any node; changes to the root's map, and range and member operations on any group, need a member.

