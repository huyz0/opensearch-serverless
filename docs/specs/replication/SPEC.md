# Cross-cluster replication, slice 1: remotes and a read-only store reader

## Serves

[ADR 0085](../../adr/0085-cross-cluster-replication-copies-published-segments-between-object-stores.md), slice 1 of 6. The owner's rule (2026-11-28): native, no Java in the runtime path. Nothing here copies a byte or writes to a leader; it makes a leader's store readable and proves what can be read.

## Change

A **remote** is a store location. `PUT _cluster/settings` accepts `cluster.remote.<alias>.store`, a document with `type` (`s3` or `fs`), `bucket` and `prefix` (s3) or `root` (fs), and an optional `profile` naming read credentials the node already holds. The setting is persisted by the cluster-settings document that exists today; no new document set and no new blob directory.

1. **The allow-list.** `OSS_REPLICATION_REMOTE_ROOTS` (empty by default, so nothing is readable) lists the `bucket[/prefix]` and directory roots a remote may sit under. The checks are the stock-repository validators of `OSS_STOCK_REPO_ROOTS` and `OSS_STOCK_REPO_S3_ROOTS`, reused rather than copied (extracted to one shared function in the slice's first commit, with the stock restore's tests unchanged): canonical path, no symlink, and no overlap in either direction with this deployment's own store. A store outside the list, or overlapping, is 400 `illegal_argument_exception` naming the rule.
2. **A read-only remote handle.** `oss-replication::remote::RemoteStore` wraps an `oss-blob` store opened from the setting. It exposes only `get` and `head` through a trait with no write method, so a write to a leader is a compile error, not a runtime check. It is metered like every store: its requests are the follower tenant's.
3. **Reading a leader.** `RemoteStore::shard_manifest(index, uuid, shard)` reads the leader shard's commit register (the key of `ShardRef::manifest_key`) and returns its generation and the files it names; `index_descriptor(index)` reads the leader's descriptor (`descriptor_key`). A missing leader index is a typed `RemoteMissing`, not a panic or a generic 500. The reads hold no lock and no lease and never list.
4. **A way to see it works.** `GET /_remote/<alias>/_info` is not a stock route and is not added. The slice's evidence is `RemoteStore` unit tests and the settings path through `PUT/GET _cluster/settings`: the stock `PUT _cluster/settings` body with `seeds` is accepted, the seeds are ignored, and the response carries the warning ADR 0085 names.

Not here: copying, a follower index, any `/_plugins/_replication` route, the poll loop, metadata following, auto-follow. `serverless.replication.enabled` is registered by this slice (default on, nothing reads it yet) so slice 2 adds no setting churn.

## Acceptance criteria

- AC-1: a remote naming a store under an allowed root is accepted and read back by `GET _cluster/settings`; one outside every root, one that overlaps this deployment's store in either direction, and one whose path is a symlink are each 400 naming the rule. With `OSS_REPLICATION_REMOTE_ROOTS` empty every remote is refused.
- AC-2: `RemoteStore` has no method that writes, deletes or lists; a compile-fail test (`trybuild`-style, or a doc test marked `compile_fail`) holds that a `put` call does not compile. The wrapped store is opened read-only: against the fs store and the emulator a write through the handle's inner store is not reachable from the crate's public API.
- AC-3: `shard_manifest` returns the generation and file names of a leader shard written by the writer crate in the same test (not a hand-built blob), for a shard with several generations; `index_descriptor` returns the leader's shard count and mappings; a missing index and a missing shard are `RemoteMissing`.
- AC-4: reading a leader shard manifest makes exactly 1 GET ; reading a descriptor makes 1 GET; neither lists, asserted by the request meter. An idle node with remotes configured makes zero requests.
- AC-5: `cluster.remote.<alias>.seeds` is accepted and ignored with a warning in the response; a `store` body with an unknown `type`, a missing `bucket`, an alias that is not a valid name, or more than 16 remotes is 400.
- AC-6: with `serverless.replication.enabled` off the remote settings still validate and persist, and nothing else changes: the existing suite passes unchanged, and both settings values run in CI.
- AC-7 (for slice 2, from [ebs-accept](../ebs-accept/SPEC.md) AC-3): starting to follow a leader whose descriptor's settings or format name `ebs` (`RemoteError::OnNodeDisks`) answers 501 `unsupported_operation_exception`, mapped in the node's route layer with an exhaustive match over `RemoteError`, and reads nothing of the leader but its descriptor; an error-contract test, seen failing at 500, holds it. Not built in slice 1: there is no follow route.
- AC-8 (slice 6a): a leader index that is a member of a shared bucket is refused by `index_descriptor` with a typed `RemoteError::Bucketed`, never read as `Missing` (its commits are in the bucket's manifest, not a shard register).
- AC-9 (slice 6a): one step of following a leader shard (`oss_meta::FollowCopy::follow_shard`) copies each leader file the follower manifest does not name at the same length, whole, into term container `t=W` with W one past the follower manifest's term, checked against its Lucene footer, then swaps the follower manifest by compare-and-swap from the generation it read to term W; a file already named keeps its location; a step over the same files reads two registers and writes nothing; a step whose swap loses is `Conflict` and leaves the winner's manifest; a leader file retired mid-step, or failing its footer check, fails it with the follower manifest untouched; a follower key already taken at another length is refused, never named; a follower commit a writer published keeps none of its files; the landed manifest carries the leader's document count and names no writer, log position or holders; the leader's store is never written.
- AC-10 (slice 6b): `PUT /_plugins/_replication/{follower}/_start` with `leader_alias` and `leader_index` creates the follower with the leader's shard count and mapping and `index.blocks.write: true` set at create, writes the follow record `<base>replications/{follower}` and its entry in the `replication-buckets/` registry (1,024 buckets, entry before record), and copies every shard once in the background; `_status` answers `BOOTSTRAPPING`, then `SYNCING`, in the stock plugin's shape (`status`, `leader_alias`, `leader_index`, `follower_index`, and `reason` when the record has one), and `REPLICATION NOT IN PROGRESS` for a name no running follow names, a stopped one included, as the stock plugin forgets a stopped follow. A follower name that exists is 400; an unknown alias or leader index 404; an `ebs` or bucketed leader 501, reading nothing of the leader but its descriptor (AC-7); with `serverless.replication.enabled` false the routes are 403 naming the setting.
- AC-11 (slice 6b): a bulk into a follower is refused 403 `cluster_block_exception`, and `PUT /{follower}/_settings` lifting `index.blocks.write` is 400 naming the follow while its record is not stopped.
- AC-12 (slice 6b): `POST /_plugins/_replication/{follower}/_stop` writes the record `stopped` by compare-and-swap (a `failed` one too, keeping its reason), ends a copy in progress, swaps each follower manifest no writer published to its own bytes (so a step that read it before conflicts), raises each follower shard head, unowned, to one past its manifest's term (the term a step in flight copies into; 1 with no manifest), replacing a head an earlier index of the name left, clears the block and marks the registry entry final; a stop asked again finishes what an interrupted one left. A document written after the stop survives janitor sweeps and a node restart, and no step lands after the stop: a step asks the record just before its swap, and a step that creates a shard's first manifest asks again after the create and deletes it at its generation on a no.
- AC-13 (slice 6b, second part): each landed step is reported to the node's janitor as published, so a file a later leader commit drops is deleted by its sweeps and no file the landed manifest names is; budget rows `replication.start.*`, `replication.status.*`, `replication.stop.*`, `replication.step.*` hold the requests.

## Test plan

AC-1 and AC-5: HTTP tests through the real settings route in `crates/node/tests/server/replication_remotes.rs`, red first by the current behaviour (an unknown setting key is refused, so the accepted-remote test fails before the code). AC-2: the compile-fail test, red first by a handle that exposes `put`. AC-3: a writer-built leader in an in-process store, red first by a reader that returns the descriptor's generation instead of the manifest's. AC-4: the meter. AC-6: the existing settings and config tests unchanged, plus one for the default.

## S3 request budget

Reading a leader shard manifest is 1 GET, a descriptor 1 GET; there is no standing cost and no poll in this slice. Rows go in [request-budgets](../../request-budgets.md).

## Switch

`serverless.replication.enabled` (`OSS_REPLICATION`), default **on** (the owner's 2026-11-28 rule that a ported plugin ships with no flag or one that is on by default; ADR 0085's "default off" predates it). Nothing is polled until a person starts a replication, so on costs nothing for an index that is not replicated; this slice adds no cost at all. The switch gates only the routes and the poll that later slices add, and `false` is the kill switch.

## Slice 6a: the apply step

Decided by two reviews and a tie-break, 2026-12-29 (brief `/mnt/project-files/index-migration/replication-streams-options.md`, "Decision"): no manifest format change (the follower manifest's file set, names and lengths, is the checkpoint); copies go to a term container above the follower manifest's term, because the follower's janitor deletes an unnamed blob only in an older term container, so a copy in flight is never taken and racing followers write the same keys with the same bytes; the caller reports the landed term and files as published so a later commit's dropped files are reclaimed. Bucketed leaders are refused until a later slice reads bucket manifests. Cost per step: 2 register GETs when nothing changed; otherwise one create and one ranged GET a buffer per file copied and one register swap, and, because each landed step raises the follower manifest's term, one janitor LIST of the shard on its next sweep (measured in the stream slice). Whatever ends a follow (`_stop`, slice 6b) raises the shard head's term to at least the manifest's before a writer may take it, or that writer's publishes are refused as stale; slice 6b holds this with a test of a writer publishing after a stop.

## Slice 6b: start, status and stop

`_start` checks the follower name is free (one GET), resolves the remote from the cluster settings (one GET), reads the leader's descriptor (one GET; `ebs` and bucketed leaders are 501 here), then creates the follower through the index service's release create (its own uuid, the leader's shard count and mapping, no bucket, the write block held from the create, and the descriptor store's own create check), writes the registry entry and then the record (a create, or a swap over the stale record of an earlier follow into a name no index holds now), and copies each shard once on a thread of the node that started it. The copy's buffers are reserved from the request-body pool before they are made. The record moves to `syncing` when every shard landed or the leader shard never published, to `failed` naming the step's error otherwise, and is left as it is when the follow was stopped or replaced meanwhile. The first part of 6b is AC-10 to AC-12; AC-13 (the janitor report and the budget rows) is its second part, with the stream worker's first step.

A copy re-reads the record before each shard and at most every 5 s within one, and stops when the record no longer names it running; a record it cannot read after four tries over about 2.6 s fails the follow naming why. A thread that cannot be started fails the follow at once.

Known limits of this slice, each owed to a later one:

- A `_start` that fails after the follower is created leaves a write-blocked follower with no record: delete the index and start again.
- A node that dies during the first copy leaves the follow `BOOTSTRAPPING` until the stream worker (slice 6d) picks it up; `_stop` still ends it.
- Deleting a follower while it follows leaves the record and the copy running until the copy fails or is stopped.
- Only the leader's shard count and mapping are copied, not its other index settings (analysis, k-NN).
- A `settings` object in the `_start` body is refused; `_status` has no `syncing_details`.

A write right after `_stop` can still be refused for as long as the node's routing cache keeps the block (seconds), as after any settings update that lifts a block.

## Risks

- The allow-list check is a security boundary: a remote must not let a request make the node read an arbitrary bucket. The stock validators are the tested code to reuse; extracting them must not weaken them, so their existing tests run unchanged and the planted-violation rule applies to the new check.
- A leader written by a different build may carry a manifest this reader does not know: `shard_manifest` returns the format error typed, and slice 2 decides what to do with it.
- Credentials: `profile` names credentials the node already holds; it never accepts a secret in the request. There is no profile mechanism yet, so slice 1 refuses a `profile` with 400 and uses the node's own credentials only; an s3 remote is read through this node's own S3 endpoint, so a node whose store is a directory refuses one.
