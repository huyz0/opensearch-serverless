# Settling the write-log epochs a member's earlier process left

## Serves

Milestone M3 of [ADR 0218](../../adr/0218-a-rust-node-joins-a-stock-cluster-through-composed-planes.md). A Rust stock member writes through the S3 node write log under a bucket lease keyed by its `node.name` ([stock shard lifecycle](../stock-shard-lifecycle/SPEC.md)), so a restarted member takes up the epochs its last process left. The lease keeper names them ahead of the process's own in every lease and never deletes them ([node-log-trim](../node-log-trim/SPEC.md) AC-5), and nothing else ever drops them. The dead-log pass judges dead nodes only, and the own-log coverage covers the quorum log only. So each restart of a member that wrote adds its last epoch to the lease for good. A lease is at most 2,048 bytes and an epoch about 45, so after some 35 restarts the lease first loses its `ebs` fields, then can no longer be written: the member's writes are refused and its next enrolment fails.

## Decision

The options brief is `/mnt/project-files/stock-mode/m3-member-log-upkeep-options.md` in the project files; two independent reviews agreed on settling the inherited epochs on the member itself first (this spec), and the departed members' logs next with the same rule.

- **The member fences exactly the inherited epochs** (a conditional create in each, as a successor's fence) and judges every shard they hold records of.
- **A shard is published** when its commit register, read by key, records a local checkpoint at or past the log's highest sequence number for it; uuids are never reused, so this holds whatever the state says.
- **A head an earlier process of the member still holds waits**: the takeover that replays it comes first. Java places primaries; the pass never takes a head.
- **Otherwise only proof of deletion settles a shard:** its uuid gone from the applied state's metadata and tombstoned in its graveyard (`data_plane::deleted`). A missing index descriptor is never proof: the member's descriptors are a projection that can lag or leave an index out, and the janitor's rule (a missing descriptor reads as deleted) is not used.
- **The lease drops them first, the slots go after:** the keeper stops naming the epochs, and only once a lease written after that has landed are their slots deleted, from the trim point each recorded through its fence.
- **The highest epoch stays named, emptied:** a process numbers its epochs above the highest its lease names, so dropping every inherited epoch would let the next process reuse a number whose slots below the recorded trim point, or a fence another member placed, may remain, and a stale blob there could hide a new write from a successor. The keeper names the highest settled epoch in their place with its trim point and landed hint past the last slot deleted; the pass that left it does not judge it again, and a later process judges it once (one fence) and keeps it the same way.
- **Only while the member follows the manager:** a pass runs only while the fence holds and a state is applied.
- **Costs:** nothing is read while nothing is inherited, the steady state. A judgment fences each epoch once, reads the headers of its unpublished range, and reads one commit register and one head per shard named. One that finds something still needed waits ten minutes, doubling to six hours. Requests scale with epochs and shards, not with time or indices.
- **A warning** is logged while the lease names 24 or more inherited epochs (about three quarters of what fits), as settling can stall: a shard that never publishes, or a deleted index whose tombstone the graveyard (500 by default) already dropped.

## Acceptance criteria

- AC-1: the lease keeper leaves a forgotten inherited epoch out of every later lease and counts the lease writes that land.
- AC-2: the judge settles a shard by a commit at or past the log, keeps it for a head an earlier process holds, and otherwise settles it only on proof of deletion; a missing descriptor keeps it.
- AC-3: a restarted member whose earlier process's writes are published drops that epoch from its lease, and deletes its slots only after a lease without it lands.
- AC-4: an unpublished write keeps the epoch, under a state that lists the index, one that only lacks it and one that tombstones it while the earlier process holds its head; once the new process takes the head, replays and publishes, the epoch is dropped.
- AC-5: a pass with the fence not holding or no applied state, or with nothing inherited, sends no request; a judgment that keeps the epochs is not repeated for ten minutes.
- AC-6: in the stock rig, a member restarted several times after writes names at most the emptied highest earlier epoch once its shards publish, and an idle restart after that numbers no epoch below it.
- AC-7: after the epochs are dropped, the lease names the highest emptied; the slots from the recorded trim point through the fence are deleted and none past it; a later process numbers its epochs above every earlier one, and the emptied epoch is not judged again by the process that left it.

## Not in this slice

- The deletes owed after the lease drops the epochs are kept in memory: a process that stops before a lease without them lands, or before the deletes run, leaves those slots for good (at most one judgment's epochs a restart), as the dead-node collector does.
- A unit a split retired never publishes again; members never split an index, so the judge has no case for it, unlike the dead-node collector.
- Commits are read from each shard's own register, not a bucket manifest: members never put an index in a compact bucket.

- Members that leave for good: their logs are judged by a dead-log pass on members, the next slice, with the same standing rule.
- Serverless nodes restarted under a stable `OSS_NODE_ID` have the same growth; the judge and the keeper are shared code, and wiring the pass there is a follow-up.
- Another member taking a head an earlier process of this member holds reads this member's lease, which names its live epochs too; whether that takeover fences a live epoch is unchanged here and left to check.
