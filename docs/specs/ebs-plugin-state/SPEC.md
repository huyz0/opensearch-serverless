# EBS plugin state: plugin registers behind the state store, and CCR

## Serves

Item 11 of the EBS plan (/mnt/project-files/design/ebs-plan.md): "Plugin state behind `StateStore`, and CCR for EBS-only indices." [ADR 0900](../../adr/0900-ebs-mode-with-pluggable-state-shard-copy-and-log-durability.md) makes the register store pluggable so that a cluster can keep its small, often-swapped state off the object store (the state role, [ADR 0902](../../adr/0902-the-state-role-is-a-raft-group-of-registers.md)).

## What exists

- **The seam.** `oss_blob::state::StateStore` (read, swap, create, delete, one bounded list) with `BlobState` (one object-store call per call), `MemState`, `MeteredState`; the state role's `GroupClient` (`crates/node/src/state_role/client.rs`) also implements it. No node setting selects a backend yet: the state-role thread plans `serverless.state.backend = blob | group` after its range slices, and offered a thin single-group backend setting sooner if asked. Nodes build every state store with `cost_stats::state_of`, so its calls count in node stats `serverless_cost.object_store`. Copy confirmations, holdings, pins and the quorum-log ensemble already go through it.
- **Plugin and cluster-document state still calls `BlobStore` registers directly.** The pattern everywhere is a marker register naming immutable content blobs:
  - `oss_meta::DocSet` (index and component templates, ingest and search pipelines, stored scripts, security config, k-NN models): marker register (at most 384 KiB) + one content blob per document. 34 non-test constructions in `crates/node/src`. Writes at admin rate.
  - `oss_meta::Monitors` (alerting monitors): index register + content blobs; `Alerts` (one register a monitor, at most 1 MiB, swapped on every run that changes the open set); `PluginJobStore` + `ScheduleRegistry` (256 shard registers a namespace, a claimed slot per item; swapped as scheduled work is claimed); `ad_checkpoint::CheckpointStore` (marker of at most 176 B + model chunk blobs, written per detector checkpoint).
  - `crates/node/src/ip2geo`: one register per datasource naming the version in use, table objects in 1 MiB chunks, plus one LIST in `datasource.rs`.
  - Out of scope here: descriptors and cluster config (the catalog; the state-role thread says ADR 0900 intends the state role to carry it eventually, and it will not move it now, so this item leaves it alone), and `ism_counts` (reads shard commit registers, which are index data).
- **Rates.** `Alerts::change`, scheduler slot claims and AD checkpoints are writes that recur with elapsed time per monitor or detector: on S3 each is a PUT (plus a GET read before). DocSet writes happen only on admin calls; its reads are cached by the node.
- **The bucket always exists.** EBS-only is a per-index opt-in; hybrid is the default and the cluster keeps its object store for everything else (catalog, leases, plugin content blobs). Every `ebs` segment still publishes to the object store today (the O3 lift that accepts `ebs` without S3 publish is not built).
- **CCR on this branch is slice 1 of ADR 0085 only**: `oss_replication::RemoteStore` reads a leader's commit register and descriptor from its object store; there is no follower, no copy and no `_plugins/_replication` route here. Since every `ebs` segment is in the object store, a later follower reads an `ebs` leader exactly as a hybrid one.

## Options

**P1. What moves now.**
- (a) Every plugin and cluster-document marker register (DocSet, Monitors, Alerts, PluginJobStore/ScheduleRegistry, CheckpointStore, ip2geo datasource registers) takes `Arc<dyn StateStore>` for registers and keeps `Arc<dyn BlobStore>` for content blobs. Nodes pass `state_of(..)`, so on today's backend each call is the same single request and the request budgets do not move. Sliced by module.
- (b) Only the modules whose register writes recur with elapsed time (Alerts, PluginJobStore/ScheduleRegistry, CheckpointStore markers), since only those are a standing cost a cheaper register store removes; DocSet and ip2geo (admin-rate) stay on `BlobStore` until a backend exists and a reason appears.
- (c) Nothing until a node can select a non-blob backend; record the item as blocked.

**P2. Content blobs.**
- (a) Stay on `BlobStore`: the object store always exists in this design, blobs are immutable (no fencing need), and some are large (ip2geo tables, model chunks).
- (b) Inline small bodies into the marker value when they fit `max_value` (saves a PUT and a GET a document). This changes the formats the Java shell shares.

**P3. Ordering between a blob and a register on two stores.** Today a writer puts its content blobs, then swaps the marker; a crash between leaves unnamed blobs (cleaned or harmless). With the marker on another backend the order still holds (blob durable before the swap is sent), and a reader reads the marker then the blob, which is durable before any marker names it.
- (a) Keep the order; no new mechanism. A test per module runs its existing race/crash tests with registers on `MemState` and blobs on the emulator.
- (b) Add a read-after-write check of the blob before the swap.

**P4. Backend wiring.**
- (a) Leave to the state-role thread's planned `serverless.state.backend`; this item only converts callers.
- (b) Ask the state-role thread for the thin single-group backend setting now, so an end-to-end boot test can run plugin state on the group.

**P5. CCR for EBS-only indices.**
- (a) Defer, like snapshots from node disks: blocked on EBS-only publish (the O3 lift) and on CCR follower slices. Record the condition that the O3-lift slice must make any CCR follow of an `ebs` leader refuse with 501 until a follower can copy from holders.
- (b) Design now a follower that copies an `ebs` leader's segments from the leader's holders over the transport.

## Decision

Two independent design reviews and a tie-break (2026-12-10).
- **P2 (a), P3 (a), P5 (a)**: both reviews agreed.
  - P2: blobs are immutable, the bucket always exists, and (b) changes shared formats.
  - P3: a blob PUT is acknowledged before the swap is sent, and S3 reads are strongly consistent while group reads are linearizable, so the order holds across two stores.
  - P5: the 501 condition is wider than first written. `RemoteStore` reads the leader's commit register and descriptor with `read_register` on the leader's bucket (`crates/replication/src/remote.rs`), so a follower also breaks if a leader's catalog or commit registers leave the bucket.
- **P1 (b), with Monitors added.** Review A chose (a), review B and the tie-break chose (b). Only alert swaps, slot claims and AD checkpoints are standing costs. Monitors moves with ScheduleRegistry because `Monitors::put` swaps both (`settle_registry`). DocSet stays on `BlobStore`, for three reasons:
  - it is admin-rate and its reads are cached;
  - `destroy` is an unconditional delete (+1 request as read and conditional delete);
  - moving it would also move global-state snapshot capture and restore.
  Constructors keep a `BlobStore` form so the call sites do not churn.
- **P4 (a).** Review A and the tie-break chose (a), review B chose (b). Review A's durability objection is stale (ADR 0903's WAL and snapshots are built). The objection that stands is capacity: one group holds 1 GiB by default, while alert sets can reach 1 MiB per monitor at up to 1,000,000 monitors. The range split of ADR 0906 answers that. The state-role thread is asked to put "plugin registers on the group" into the acceptance test of `serverless.state.backend`.

Found by the reviews:
- **A bug today (review A):** `DocSet::put` and `Monitors::put` delete the new content blob when the marker swap returns `Err`. The trait says an `Err` may have applied, so the marker can name a deleted blob. On S3 this takes a lost response; on a consensus backend, any leader change.
- **PS-i as built:** after an ambiguous swap, a change reads before it deletes, and a change whose own swap landed unseen is done (a create no longer answers "already exists" to itself; a monitor is registered). A landed change whose answer was lost leaves the bytes it replaced unnamed, which costs storage only. Two failure paths gain one read: every attempt lost, and an error from the swap.
- **PS-v as built (ip2geo):** the datasource, marker and retired registers are in the plugin state store (`TableStore::with_state`, `Datasources::with_state`); table objects stay on the blob store. `names()` lists the state store's prefix. The flat page alone does not work on the default backend: there `StateStore::list` is the bucket's LIST, and the tables' objects (hundreds a datasource) share the prefix, so a page of 3 × (MAX_DATASOURCES + 1) keys would see one datasource. So each further page starts past every key of the last name seen (`start_after` = prefix, name, `0`, the byte after `/`), and a page that finds no new name ends the walk. A state store holding only registers answers in one page; the default backend pays one LIST a datasource plus one that finds the end, at most MAX_DATASOURCES + 1 (row `ip2geo.names.lists`, 10 for 9 datasources). Before, it was one delimited LIST. It is paid by a create of a new name and by an explicit list, never by a lookup. A name is still counted while a deleted datasource's objects wait for the reclaim, as before. Not taken: the schedule's names (no LIST, but a name created and not yet registered, or one whose objects wait for the reclaim, would not count against the most), and a delimiter on `StateStore::list` (the state role's seam). A marker or retired swap that applied but answered `Conflict(None)` is an error as before (a refresh retries; at worst a version is left unretired, storage only).
- **PS-iv as built (AD):** the checkpoint marker is in the plugin state store, chunks on the blob store. A write whose swap answers `Conflict(None)` reads the marker again and is applied when it finds its own (and then deletes the chunks it replaced); a delete whose tombstone swap answers so still deletes the chunks the replaced marker named. A tombstone swap that answers an error and applied leaves those chunks as unnamed storage (the delete route ignores the error). **Tombstones stay** (AC-8): a tombstone is what stops a writer that loaded no marker, or paused before its swap, from bringing a deleted detector back, and nothing bounds how long such a writer pauses, so removing one needs a grace period and a sweep that finds old tombstones without listing. That is worth building only once plugin registers live on a group, where each costs about 200 bytes of a 1 GiB budget (96 bytes of entry overhead, a key of 60 to 100 bytes for ids of usual length, a value of a few bytes): a million deleted detectors is about 0.2 GiB.
- **Group register limit (tie-break):** `GroupStore` inherits `max_value` 16 MiB, unchecked against its 1 GiB budget. Raised with the state-role thread.
- **Mixed fleet:** a cluster on a group backend hides converted registers from a Java shell. ADR 0900 already rules out a mixed fleet for EBS mode. Hybrid clusters keep the blob backend.
- **AD tombstones** are never deleted (`ad_checkpoint.rs`). This is free on S3 but grows a group without bound; decided in PS-iv below (they stay).
- **ip2geo's `names()`** lists one prefix that mixes registers and table chunks with `list_children`. `StateStore::list` has no delimiter, so a flat page of at most 3 × (MAX_DATASOURCES + 1) register keys is deduplicated by name.

## Acceptance criteria

- AC-1: A marker swap that returns `Err` but applied leaves the blob it names readable, for `DocSet::put` and `Monitors::put`. Tested red first with a store that applies and then errs.
- AC-2: `ScheduleRegistry` (with `PluginJobStore` and the claims in `schedule_registry/active.rs`), `Monitors`, `AlertRegistry`, `Alerts`, the AD checkpoint marker and the ip2geo registers read and write registers only through `Arc<dyn StateStore>`. `Monitors` and its registry share one state store, by construction.
- AC-3: On the default backend every S3 request-budget row of the converted paths is unchanged, except ip2geo `names()`. That row changes to the flat page and is stated.
- AC-4: Each converted module's race and crash tests also run with registers on `MemState` and blobs on the emulator. A crash between the blob PUT and the swap leaves the old state readable and only an unnamed blob behind.
- AC-5: New `state_ops` budget rows: a claimed run with no alert change, and an AD checkpoint write, each at an exact count.
- AC-6: A tree check refuses any `BlobStore` register call (`read_register`, `swap_register`, `create_register`, `delete_register`) in a converted file. It has a planted violation in `scripts/selftest-checks.py` and a row in `docs/mechanical-gates.md`.
- AC-7: A `CapacityExceeded` or `Unavailable` from the state store on a claim, alert or checkpoint write answers 429 or 503, never 400.
- AC-8: AD deletes remove the tombstone marker once its chunks are deleted, or the spec records why not, with a test of the chosen behaviour.
- AC-9: ip2geo `names()` on `MemState` returns each datasource once at `MAX_DATASOURCES` with all register kinds present, and refuses one more.
- AC-10: The plan records P5's condition: the O3-lift slice refuses a CCR follow of an `ebs` leader (or a leader whose catalog or commit registers left the bucket) with 501, with a test.

## Slices

- PS-i: AC-1.
- PS-ii: ScheduleRegistry, PluginJobStore and active claims (AC-2..AC-5 for them), plus the tree check (AC-6).
- PS-iii: Monitors, AlertRegistry and Alerts (AC-7).
- PS-iv: the AD marker and tombstones (AC-8).
- PS-v: ip2geo (AC-9).
- AC-10 is a plan entry, made when the spec is decided.
