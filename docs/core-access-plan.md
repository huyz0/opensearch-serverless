# Core REST prerequisites for items 15–21

[Delivered operations and remaining limits for 15, 16, 18, 20 and 21](bounded-admin.md). The earlier assessment below records the original gaps and longer-term prerequisites. The linked API guide supersedes those delivery decisions.

The [original inventory](core-rest-plan.md) counts path shapes. This plan
separates observable lag from loss of data or ownership. Numbers in the
future designs below are proposed ceilings, not measurements.

## 17 and 19 · Named index access changes

The [access routes](../crates/node/src/settings_route/access.rs) accept a
single concrete name on a node with writer and coordinator enabled.
Use an administrator with `all_access` under security. No request body.

| Request | Persistent effect |
| --- | --- |
| `PUT /logs/_block/write` | Set `index.blocks.write` to true. Also supports `read`, `read_only` and `metadata` with the matching settings semantics. |
| `PUT /logs/_settings` with `{"index.blocks.write":false}` | Lift this manual block only. |
| `POST /logs/_close` | Set the independent `index.serverless.closed` marker. Apply both read and write restrictions on descriptor admission. |
| `POST /logs/_open` | Remove that marker. All manual blocks remain, including changes made during closure. |

**Consistency contract.** HTTP 200 with `acknowledged: true` confirms that
the descriptor holds the requested state at the read or successful swap.
`shards_acknowledged: false` means the service did not wait for shard owners.
A successful close is an access restriction. It does not unload every shard,
flush pending writes, create a recovery point or establish a safe resize
barrier. A write already admitted can still commit. A cached descriptor can
continue to admit operations. Roll this out to every role before relying on
it. Older binaries and the Java shell may ignore the marker.

Fresh descriptor-based reads and writes see the restriction through the
existing block paths and can return 403. Held searches recheck on use per
[ADR 0205](adr/0205-a-held-shard-rechecks-its-descriptor-so-a-read-block-takes-effect.md).
The recheck interval defaults to 30 seconds. Zero disables it, so an existing
reader may keep answering until eviction. Concurrent requests, failed reads
and old search contexts preclude a hard deadline. This is unsuitable as a
security revocation or a data migration lock. For stronger sequencing, stop
upstream writers and independently verify completion of prior work.

Read the descriptor through `GET /logs/_settings?flat_settings=true`.
Cluster metadata and CAT indices report `close`. Index resolution reports
`closed` and filters concrete wildcard matches by `expand_wildcards`.
Routing and shard counts still describe the retained layout. The existing
ISM actions continue to manipulate their read and write settings as a pair.
ISM open cannot clear a REST close and REST open cannot clear ISM blocks.

**Cost and conflicts.** One lookup, at most one conditional descriptor swap,
no LIST or shard fan-out. The storage backend may read the register during
the swap. A repeat that changes nothing avoids the write. A stale generation
returns 409. Recheck the index identity and desired state before retrying.
A restore in progress refuses all three operations with 409 because completion
replaces the settings. The read_only setting blocks data writes here.
Use metadata for metadata changes. Metadata blocks prevent open and close. No wildcard, list, alias expansion
or automatic all-index mutation. A caller can enumerate catalog pages,
apply changes individually and record successes. The sequence has no
cross-index atomicity. A read of a descriptor is not proof of convergence.

**Stronger acknowledgment later.** Carry a version on existing admission
and owner messages. Stop admitting earlier versions and count outstanding
work per active owner epoch. Wait only on explicit requests within a deadline.
Replacement owners must reject stale admissions before serving. Keep the
current acknowledgment on timeout or uncertainty. Require failover, delayed
bulk and retry tests before returning a positive shard acknowledgment.

## 15 · Data stream stats

1. Read the [stream record](../crates/node/src/data_stream_route/render.rs)
   once for backing order and timestamp field. Return a cursor tied to name,
   stream generation, membership and next backing shard. Reject changed
   membership with 409 and restart. Global discovery should consume one raw
   descriptor page including non-streams, as root mapping pages do.
2. Reuse the [CAT commit accounting](../crates/node/src/cat_route/sizes.rs)
   on at most 16 shard commits per explicit page. Charge missing commits
   against that limit. Count backing UUIDs once across page boundaries.
   Reduce bytes by checked addition and timestamps by maximum. A client
   seeking top N can keep N completed stream totals across pages.
3. Supply the missing timestamp during existing indexing and merge work.
   Reuse an existing segment maximum when available. A maximum over deleted
   documents is an upper bound, which may persist until merge. Label it as
   such. For old segments without maxima, report unavailable or explicitly
   request a separate search. Never convert unknown to zero. Do not add
   a per-shard summary object, refresh-time scan or idle recomputation.
4. Verify out-of-order timestamps, deleting the newest hit, rollover between
   pages, empty shards and mixed old commits. Prove zero extra store writes
   and measure commit growth before enabling a format extension. Even with
   stable membership the totals span different commit times. The current
   stream descriptor alone cannot produce this response.

## 16 · Rethrottle by-query tasks

1. Add a rate and revision to the existing task owner. Use the
   [task forwarding path](../crates/node/src/by_query/task_forward.rs) once
   per change, check owner and action, reject unknown or finished IDs and
   deduplicate a repeated revision. Never broadcast.
2. Move pacing before the next page in the [document walk](../crates/coordinator/src/docs/by_query.rs).
   Save shard, continuation and counters, release page memory and worker,
   and schedule one wakeup per active task. Share a monotonic allowance
   across [slices](../crates/node/src/by_query/sliced.rs) so more slices
   cannot multiply the budget. Cancellation and speedups wake that task.
3. Report the accepted rate immediately. An admitted batch can finish at
   the prior rate. Test with a fake clock for unlimited, slow, accelerated,
   cancelled and expired tasks. Bound queued continuations by the existing
   task limit and demonstrate no timer for idle or unlimited tasks. The
   current synchronous walk cannot yield while preserving its continuation.

## 18 · Data stream membership

1. Start with one stream and at most 16 explicit actions. Read its current
   generation, validate the **entire** prospective list and reject removal
   of the write index. Use UUIDs to prevent accidental name reuse.
2. Before allowing detach, define how detached backing indices can be
   addressed, retained and later deleted. Before allowing attach, establish
   exclusive ownership. A stream CAS alone cannot arbitrate two streams
   claiming the same index. Reuse authoritative descriptor ownership and
   bounded operation IDs for idempotent recovery. No periodic reconciler.
3. Permit stale discovery hints only if read and delete paths revalidate
   ownership. The [stream deletion path](../crates/node/src/data_stream_route/mod.rs)
   currently walks the membership and deletes backing incarnations. Race
   delete, rollover, reattachment and failed swaps in the emulator. Keep
   cross-stream transfers disabled until recovery cannot delete a new
   owner's data. Never split one action list into independent commits.

## 20 · Clone, split and shrink

1. Start with a same-layout clone. Require a pinned immutable generation,
   not just the access restriction above. Validate the target name and
   reserve a hidden target identity. Bind retries to source UUID and commit.
2. Reuse immutable references in bounded manifest batches only where
   garbage collection protects shared data after either index is deleted.
   Publish the target once every reference is durable. Resume on demand
   or reclaim abandoned work in an existing sweep. Reject backends that
   would have to copy all document bytes.
3. For split and shrink, additionally prove document routing and live-doc
   masks across [unit layouts](../crates/format/src/unit_layout.rs). Compare
   IDs, counts and routing before and after recovery. Internal partition
   movement does not create a separately owned target. Test a crash after
   each batch, source deletion and cleanup of the last reference.

## 21 · Historical snapshot clone

1. Admit only completed immutable captures initially. Resolve one source
   generation and validate the selected index set. Reject live captures
   and unsupported repositories before staging. A new capture could contain
   different documents and cannot substitute for this operation.
2. Establish a target pin while the source is still protected. Coordinate
   [source release](../crates/meta/src/snapshot_remove.rs) and acquisition
   so no garbage-collection pass sees a gap. The current [snapshot pins](../crates/janitor/src/gc/snapshot_pins.rs)
   retain an entire index incarnation. Measure retained bytes as well as
   requests. Sharing one small marker can retain large obsolete segments.
3. Publish through one target generation change after all references are
   safe. Carry an idempotency key and bound staging by the snapshot record
   limit. Test concurrent release, target collisions, restore after source
   deletion, restart before publication and reclamation after the last
   deletion. Reuse this lifetime protocol for item 20 where applicable.

## Delivery order

Ship the single-record changes first. Next isolate task continuations and
collect timestamp availability during existing commit work. Prototype
single-stream ownership independently. Prove snapshot reference protection
before reusing it for index clone, then add routing changes last. Each
future step requires metered failure tests and no additional idle requests.
