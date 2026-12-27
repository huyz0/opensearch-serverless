# Settling the write-log epochs a serverless node's earlier process left

## Serves

A serverless node restarted under a stable node id (a StatefulSet pod, a fixed `OSS_NODE_ID`) reads its own lease at boot and names the S3 write-log epochs its earlier process left ahead of its own in every later lease ([node-log-trim](../node-log-trim/SPEC.md) AC-5). Nothing drops them: the [dead-log pass](../node-dead-log-pass/SPEC.md) collects only nodes whose lease is not live, and the own-log coverage ([ebs-quorum-upkeep](../ebs-quorum-upkeep/SPEC.md) U3) covers the quorum log only. Each restart of a node that wrote adds an epoch for good; a lease is at most 2,048 bytes, so after some 33 restarts it can no longer be written and the node can neither write nor enrol. Their slots are never deleted either. Stock members had the same gap and settle it themselves ([stock-log-upkeep](../stock-log-upkeep/SPEC.md)); this is the serverless side.

## Decision

Options brief `/mnt/project-files/stock-mode/serverless-inherited-epochs-options.md` in the project files; two independent reviews agreed on Q1 A, Q2 A and Q3 with additions, and a third broke their tie on dry runs.

- **Judged by the descriptors, as a dead node's log is:** the index descriptors are authoritative here (deletes are tombstoned), so a shard whose index is gone, recreated, or a unit a split retired is settled, as in the dead-log pass (`Collector::judge_inherited`). Otherwise a shard is published once its commit register records a local checkpoint at or past the highest sequence number the epochs hold of it.
- **Commit first, then the head:** a shard whose commit already holds what the epochs hold of it is settled whoever holds its head, so an idle, published shard an earlier process still holds costs no take. Only a shard still needed whose head an earlier process of this node holds is taken by this process (at most 16 a try), which replays it; it is judged again on the next try.
- **Exactly the inherited epochs are fenced,** with this process's term, through a reader of their own; never this process's open epochs (the takes' shared reader fences the whole lease).
- **Delete, then forget, then write the lease:** while this process still holds the lease (a newer process of the id inherited the same epochs and judges them itself, so a replaced process neither takes nor deletes), and once every shard is settled, each epoch's slots go from above its fence down, the fence last (`NodeLogStore::delete_settled`, shared with stock members), while the lease still names them; then the keeper stops naming them and the lease is written at once, so a take reading the lease stops fencing them. A stop or a failed delete leaves them named for the next try.
- **Where and when:** a cover in the dead-log pass, on its thread and cadence, which runs when a lease refresh posts a snapshot; the first pass after start looks, then, while some stay, after a wait of ten minutes, doubling to six hours while a try makes no progress. Only where the committer writes the lease (an S3 committer).
- **Dry runs honour it:** with `serverless.janitor.dry_run` the cover does nothing, like the own quorum-log coverage: a dry run deletes nothing, and this deletes slots.
- **Costs:** nothing while nothing is inherited, the steady state. A try fences each inherited epoch (reads up to its end and a conditional create), reads one descriptor (cached), one commit register and, for a shard still needed, one head per shard named, and deletes at least four unbilled batches per settled epoch, then one lease write. Requests scale with epochs and shards, not with time or indices.
- **A warning** is logged while the lease names 20 or more inherited epochs.

## Acceptance criteria

- AC-1: a restarted node drops a published inherited epoch from its lease, deletes its slots and takes nothing, though the earlier process still holds the shard's head; with nothing inherited it makes no request.
- AC-2: an inherited epoch holding an unpublished record stays named; the shard is taken by the new process, which replays the record and writes on, and once it publishes the epoch's slots go and the lease drops it.
- AC-3: a failed delete leaves the epoch named and the next try finishes it.
- AC-4: a process a newer process of the same id replaced takes and deletes nothing.
- AC-7: a shard another node took over settles the epoch with no take by this process.
- AC-5: a dry run leaves the inherited epochs and their slots alone.
- AC-6: stock members use the same range and delete helpers, their tests unchanged.

## Not in this slice

- A node in dry run keeps every inherited epoch, so some 33 restarts with writes between still end in a lease too large to write; turn dry run off.
- A node whose committer writes the quorum log keeps naming the S3 epochs it inherited from before it did; they never grow, their slots stay.
- A take that read the lease before it was written without the epochs may fence one of them after its slots went: one fence blob stays, storage only.
- A take this cover makes reads the node's whole lease, as a take a write makes does, so it fences this process's open epoch too and the process's next append opens a new one.
- A delete that fails after a batch below the fence lets the next try fence lower; if that is more than 1,024 slots under the old fence, the old fence blob stays, storage only.
- A shard that never publishes (its index never written again and its head never released) keeps its epochs, and the warning says so.
