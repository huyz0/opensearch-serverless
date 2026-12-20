# Quorum write log for hybrid indices (spike)

Status: spike on a branch cut from `feature/ebs-mode`; nothing here changes a default.

## Problem

A `hybrid` index acks a write once the node's S3 log PUT lands: one window (100 ms by default) plus one PUT, about 125 ms, and 5 to 10 log PUTs a second on a busy node. The quorum write log built for `ebs` indices ([ADR 0901](../../adr/0901-quorum-write-log-for-ebs-indices.md)) acks once the writer's replica and one peer in another zone hold the entry: a few milliseconds, and no S3 request. In a hybrid index the S3 segments stay the durable copy, so the quorum log only has to hold what is not yet published, exactly as the S3 log does today.

The question the spike answers: can a hybrid index use the quorum log for its writes, and what does that cost in S3 requests and cross-zone bytes, against what it saves?

## Change

- A new index setting, `index.serverless.write_log`: `s3` (default) or `quorum`. Static (set at create only), like `index.serverless.storage.mode`, because a shard's writers must all log to the same kind of log for a takeover to find its writes.
- A `hybrid` index with `write_log: quorum` is treated by the writer as an `ebs` index is for logging: its shards stage in the node's quorum log committer, a takeover reads its predecessors' quorum logs, its units do not split, and a node without the quorum log refuses to open it. Its storage stays `hybrid`: its copy gate and min copies follow the storage mode and the index settings, unchanged, and its commits publish to the object store as any hybrid index's.
- `IndexInfo.ebs` keeps its meaning in the writer, "writes go to the quorum log"; it is now true for `ebs` storage or `write_log: quorum`.
- A create accepts `write_log: quorum` (unlike `storage.mode: ebs`, which answers 501) where the fleet writes the quorum log (`serverless.wal.node_log.quorum.enabled`, read at start), and answers 501 elsewhere: the object store still holds every published write, and the quorum log is built and tested on this branch. Turning the quorum log on asserts that every writer is a node of this build: a Java shell writer logs to S3 only and would replay no quorum entry (ADR 0901), as for `ebs` indices.

Not in this change: a cluster default, choosing the log by a node's byte rate, moving an existing index between logs, a longer publish delay in quorum mode (measured separately), mixed fleets (a node without this change reads the setting as `s3` and would take over a quorum shard from the S3 log only: the branch is not deployed mixed).

## Acceptance criteria

- AC-1: `index.serverless.write_log` takes `s3` and `quorum` at create, refuses any other value with 400, and is static; `quorum` answers 501 on a fleet with `serverless.wal.node_log.quorum.enabled` off, where no writer could open the index.
- AC-2: an index whose settings name `write_log: quorum` (and no storage mode, or `hybrid`) is routed as quorum-logged; `write_log: s3` or unset is not; a non-hybrid storage mode stays quorum-logged whatever `write_log` says; its copy gate is the hybrid one (the index's own or the cluster's), not forced to enforce.
- AC-3: booted, three zones, quorum log on: writes to a `write_log: quorum` index ack, land in the quorum log (its appended entries grow), put nothing in the S3 node log, and after a refresh their segments are in the object store and searchable.
- AC-4: booted, the writer of a `write_log: quorum` index killed with acked, unpublished writes: a survivor takes the shard, replays them from the quorum log, and serves them.
- AC-5: measured (provisional, booted, S3 emulator with latency): ack latency p50/p99, PUT and GET rates, and estimated cross-zone bytes (from the acked bulk bodies and the measured per-append frame) for the same load on a `write_log: s3` and a `write_log: quorum` index, recorded in RESULTS.md with the cross-zone cost at $0.01/GB each way.

## S3 request budget

A quorum-logged hybrid shard makes no node log PUT; its publish, register and segment requests are those of any hybrid shard. The quorum log's register (one CAS an epoch open, close or roll) is shared by the node's quorum-logged shards, whatever their number.

## Switch

The setting itself, default `s3`: no index changes unless created with `quorum`.

## Risks

- A process whose own live quorum log holds unpublished entries of a shard does not reopen it ([ebs-quorum-writer](../ebs-quorum-writer/SPEC.md)); hybrid shards sleep and are evicted more than `ebs` ones, so this refusal may be met more often. It loses nothing.
- A restore of a snapshot taken from a `write_log: quorum` index keeps the setting; on a fleet without the quorum log its writes are refused (503) until the quorum log is on.

- Mixed fleets (above): out of scope for the spike; a rollout needs every node to read the setting before any index sets it.
- Cross-zone bytes: each logged byte goes to two peers. Break-even with S3 log PUTs was measured at 0.4 to 1.2 MB/s of records a node ([ebs-quorum-measure](../ebs-quorum-measure/RESULTS.md)).
